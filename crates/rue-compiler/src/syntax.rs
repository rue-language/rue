//! Shared lexing and parsing kernels.
//!
//! Source-snapshot and multi-file compiler entry points use this module so
//! their syntax work is measured once, at the point where it is performed.

use tracing::{info, info_span};

use crate::{CompileErrors, Lexer, MultiErrorResult, Parser, SourceView, ThreadedRodeo};

#[derive(Debug)]
pub(crate) struct TransientTokenBuffer {
    tokens: Vec<rue_lexer::Token>,
    #[cfg(test)]
    lifetime: std::sync::Arc<()>,
    #[cfg(test)]
    parser_reused_allocation: bool,
}

impl TransientTokenBuffer {
    fn new(tokens: Vec<rue_lexer::Token>, parser_reused_allocation: bool) -> Self {
        #[cfg(not(test))]
        let _ = parser_reused_allocation;
        Self {
            tokens,
            #[cfg(test)]
            lifetime: std::sync::Arc::new(()),
            #[cfg(test)]
            parser_reused_allocation,
        }
    }

    pub(crate) fn as_slice(&self) -> &[rue_lexer::Token] {
        &self.tokens
    }

    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut rue_lexer::Token> {
        self.tokens.iter_mut()
    }

    #[cfg(test)]
    pub(crate) fn lifetime_probe(&self) -> std::sync::Weak<()> {
        std::sync::Arc::downgrade(&self.lifetime)
    }

    #[cfg(test)]
    pub(crate) fn parser_reused_allocation(&self) -> bool {
        self.parser_reused_allocation
    }
}

/// Work performed while lexing and parsing source files.
///
/// Token counts include every token retained by the recovering lexer,
/// including its EOF token. Source bytes use UTF-8 byte lengths, matching
/// Rue's byte-based spans.
/// Values describe one bounded syntax run; they are neither process-global
/// totals nor metadata attached to a reusable parsed artifact. Import discovery
/// treats one provenance-preserving fixed-point lifecycle as a bounded run, so
/// its values sum only the actual calls made across that lifecycle's snapshot
/// expansions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyntaxWork {
    /// Number of lexer invocations.
    pub lexer_invocations: usize,
    /// Number of parser invocations.
    pub parser_invocations: usize,
    /// Total source bytes presented to the lexer.
    pub lexed_bytes: usize,
    /// Total tokens produced by successful lexer invocations.
    pub tokens: usize,
}

pub(crate) struct FileParseOutcome {
    pub(crate) result: MultiErrorResult<std::sync::Arc<rue_parser::Ast>>,
    pub(crate) recovered: Option<std::sync::Arc<rue_parser::Ast>>,
    pub(crate) diagnostics: CompileErrors,
    pub(crate) interner: ThreadedRodeo,
    pub(crate) tokens: TransientTokenBuffer,
    pub(crate) work: SyntaxWork,
}

/// `shared_source` is the shared buffer holding `source`'s text, when the
/// caller has one; a compact lossless structure retains it instead of a copy.
pub(crate) fn parse_file(
    source: SourceView<'_>,
    interner: ThreadedRodeo,
    syntax_mode: rue_parser::syntax::SyntaxMode,
    shared_source: Option<&std::sync::Arc<String>>,
) -> FileParseOutcome {
    let _file_span = info_span!("parse_file", path = %source.path).entered();
    let mut work = SyntaxWork {
        lexer_invocations: 1,
        lexed_bytes: source.source.len(),
        ..SyntaxWork::default()
    };

    let lexer = Lexer::with_interner_and_file_id(source.source, interner, source.file_id);
    let (tokens, interner, lexer_errors) = {
        let _span = info_span!("lexer").entered();
        lexer.tokenize_recovered_preserving_interner()
    };

    work.parser_invocations = 1;
    work.tokens = tokens.len();
    info!(token_count = tokens.len(), "lexing complete");
    let token_allocation = tokens.as_ptr() as usize;

    // A lexer resource failure means the token stream is incomplete. Preserve
    // the fatal diagnostic as the sole owner and keep the parser from turning
    // that partial stream into a retained AST.
    if lexer_errors.iter().any(|error| {
        matches!(
            &error.kind,
            rue_error::ErrorKind::CompilerResourceLimit(_)
                | rue_error::ErrorKind::CompilerResourceExhaustion(_)
        )
    }) {
        work.parser_invocations = 0;
        return FileParseOutcome {
            result: Err(lexer_errors.clone()),
            recovered: None,
            diagnostics: lexer_errors,
            interner,
            tokens: TransientTokenBuffer::new(tokens, true),
            work,
        };
    }

    let (ast, interner, tokens, parser_errors) = {
        let _span = info_span!("parser").entered();
        let parser = Parser::new(tokens, interner);
        parser.parse_recovered_with_syntax(source.source, shared_source, syntax_mode)
    };

    let parser_reused_allocation = tokens.as_ptr() as usize == token_allocation;
    let mut diagnostics = lexer_errors;
    diagnostics.extend(parser_errors);
    let recovered = ast.map(std::sync::Arc::new);
    let result = match &recovered {
        Some(ast) => diagnostics.clone().into_result_with(ast.clone()),
        None => Err(diagnostics.clone()),
    };

    FileParseOutcome {
        result,
        recovered,
        diagnostics,
        interner,
        tokens: TransientTokenBuffer::new(tokens, parser_reused_allocation),
        work,
    }
}

/// Re-lex one immutable parsed source for token presentation.
///
/// This projection is intentionally outside [`SyntaxWork`]: it neither parses
/// nor publishes compiler input and must not masquerade as canonical frontend
/// work. Callers scope the returned allocation to their retainable view or
/// presentation request.
pub(crate) fn token_presentation(
    source: SourceView<'_>,
) -> (
    std::sync::Arc<[rue_lexer::Token]>,
    std::sync::Arc<lasso::RodeoResolver>,
) {
    let lexer =
        Lexer::with_interner_and_file_id(source.source, ThreadedRodeo::new(), source.file_id);
    let (tokens, interner) = lexer
        .tokenize_preserving_interner()
        .expect("a published parsed source must lex identically for presentation");
    (tokens.into(), std::sync::Arc::new(interner.into_resolver()))
}

#[cfg(test)]
mod tests {
    use ahash::AHashMap;
    use std::sync::Arc;

    use rue_error::ErrorKind;
    use rue_span::FileId;

    use super::*;
    use crate::unstable::{ColorChoice, MultiFileFormatter, MultiFileJsonFormatter, SourceInfo};
    use crate::{CompilerSession, Item, SourceMetadata, SourceSnapshot};

    fn snapshot(entries: &[(u32, &str, &str)]) -> SourceSnapshot {
        let physical_paths: AHashMap<_, _> = entries
            .iter()
            .map(|&(id, path, _)| (FileId::new(id), path.to_owned()))
            .collect();
        let metadata = SourceMetadata::new(
            FileId::new(entries[0].0),
            physical_paths.clone(),
            physical_paths,
        )
        .unwrap();
        let contents = entries
            .iter()
            .map(|&(id, _, source)| (FileId::new(id), Arc::new(source.to_owned())))
            .collect();
        SourceSnapshot::new(metadata, contents).unwrap()
    }

    #[test]
    fn parser_budget_is_per_file_and_later_files_are_still_parsed() {
        fn malformed_items(prefix: &str) -> String {
            let mut source = String::new();
            for index in 0..rue_parser::PARSER_DIAGNOSTIC_BUDGET + 25 {
                source.push_str(&format!("fn {prefix}_{index}(,) -> i32 {{ 0 }}\n"));
            }
            source
        }

        let first = malformed_items("first");
        let second = malformed_items("second");
        let snapshot = snapshot(&[
            (10, "first.rue", &first),
            (20, "good.rue", "fn good() {}"),
            (30, "second.rue", &second),
        ]);

        let mut session = CompilerSession::new();
        let update = session.update(&snapshot);
        let work = update.work();
        let errors = update.into_result().unwrap_err();
        let summaries = errors
            .iter()
            .filter(|error| matches!(error.kind, ErrorKind::ParserDiagnosticsOmitted { .. }))
            .collect::<Vec<_>>();

        assert_eq!(errors.len(), 2 * (rue_parser::PARSER_DIAGNOSTIC_BUDGET + 1));
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].span().unwrap().file_id, FileId::new(10));
        assert_eq!(summaries[1].span().unwrap().file_id, FileId::new(30));
        assert_eq!(work.syntax.parser_invocations, 3);

        let source_info = SourceInfo::new(&first, "first.rue");
        let text = MultiFileFormatter::with_color_choice(
            [(FileId::DEFAULT, source_info.clone())],
            ColorChoice::Never,
        )
        .format_error(summaries[0]);
        assert!(
            text.contains(
                "[E0103]: additional parser diagnostics omitted after the first 100 errors"
            )
        );

        let json_formatter = MultiFileJsonFormatter::new([(FileId::DEFAULT, source_info.clone())]);
        let json = json_formatter.format_error(summaries[0]).to_json();
        assert_eq!(json, json_formatter.format_error(summaries[0]).to_json());
        assert!(json.contains("\"code\":\"E0103\""));
        assert!(json.contains(
            "\"message\":\"additional parser diagnostics omitted after the first 100 errors\""
        ));
    }

    #[test]
    fn lexer_budget_is_per_file_and_later_files_are_still_lexed() {
        fn malformed_tokens() -> String {
            "$".repeat(rue_lexer::LEXER_DIAGNOSTIC_BUDGET + 25)
        }

        let first = malformed_tokens();
        let second = malformed_tokens();
        let snapshot = snapshot(&[
            (10, "first.rue", &first),
            (20, "good.rue", "fn good() {}"),
            (30, "second.rue", &second),
        ]);

        let mut session = CompilerSession::new();
        let update = session.update(&snapshot);
        let work = update.work();
        let errors = update.into_result().unwrap_err();
        let summaries = errors
            .iter()
            .filter(|error| matches!(error.kind, ErrorKind::LexerDiagnosticsOmitted { .. }))
            .collect::<Vec<_>>();

        assert_eq!(errors.len(), 2 * (rue_lexer::LEXER_DIAGNOSTIC_BUDGET + 1));
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].span().unwrap().file_id, FileId::new(10));
        assert_eq!(summaries[1].span().unwrap().file_id, FileId::new(30));
        assert_eq!(work.syntax.lexer_invocations, 3);
        assert_eq!(work.syntax.parser_invocations, 3);

        let source_info = SourceInfo::new(&first, "first.rue");
        let text = MultiFileFormatter::with_color_choice(
            [(FileId::DEFAULT, source_info.clone())],
            ColorChoice::Never,
        )
        .format_error(summaries[0]);
        assert!(
            text.contains(
                "[E0010]: additional lexer diagnostics omitted after the first 100 errors"
            )
        );

        let json_formatter = MultiFileJsonFormatter::new([(FileId::DEFAULT, source_info.clone())]);
        let json = json_formatter.format_error(summaries[0]).to_json();
        assert_eq!(json, json_formatter.format_error(summaries[0]).to_json());
        assert!(json.contains("\"code\":\"E0010\""));
        assert!(json.contains(
            "\"message\":\"additional lexer diagnostics omitted after the first 100 errors\""
        ));
    }

    #[test]
    fn returned_interner_survives_lex_and_parse_failures() {
        let lex_source = SourceView::new("lex.rue", "fn lex_name() { $ }", FileId::new(1));
        let FileParseOutcome {
            result, interner, ..
        } = parse_file(
            lex_source,
            ThreadedRodeo::new(),
            rue_parser::syntax::SyntaxMode::Off,
            None,
        );
        assert!(result.is_err());
        let lex_name = interner.get("lex_name").unwrap();
        assert_eq!(interner.resolve(&lex_name), "lex_name");

        let parse_source = SourceView::new("parse.rue", "fn parse_name( { }", FileId::new(2));
        let FileParseOutcome {
            result, interner, ..
        } = parse_file(
            parse_source,
            interner,
            rue_parser::syntax::SyntaxMode::Off,
            None,
        );
        assert!(result.is_err());
        let parse_name = interner.get("parse_name").unwrap();
        assert_eq!(interner.resolve(&lex_name), "lex_name");
        assert_eq!(interner.resolve(&parse_name), "parse_name");

        let good_source = SourceView::new("good.rue", "fn good_name() {}", FileId::new(3));
        let FileParseOutcome {
            result, interner, ..
        } = parse_file(
            good_source,
            interner,
            rue_parser::syntax::SyntaxMode::Off,
            None,
        );
        let parsed = result.unwrap();
        let Item::Function(function) = &parsed.items[0] else {
            panic!("expected a function");
        };

        assert_eq!(interner.resolve(&lex_name), "lex_name");
        assert_eq!(interner.resolve(&parse_name), "parse_name");
        assert_eq!(interner.resolve(&function.name.name), "good_name");
    }

    #[test]
    fn parse_file_retains_later_syntax_after_lex_and_parse_errors() {
        let source = "fn broken( -> i32 { 0 } $ fn kept() {}";
        let outcome = parse_file(
            SourceView::new("recovered.rue", source, FileId::new(7)),
            ThreadedRodeo::new(),
            rue_parser::syntax::SyntaxMode::Off,
            None,
        );
        let ast = outcome.recovered.expect("recovery should retain the AST");
        assert!(!outcome.diagnostics.is_empty());
        assert!(matches!(ast.items.first(), Some(Item::Error(_))));
        assert!(
            ast.items
                .iter()
                .any(|item| matches!(item, Item::Function(_)))
        );
        assert!(outcome.tokens.as_slice().iter().any(|token| {
            matches!(token.kind, rue_lexer::TokenKind::Ident(name) if outcome.interner.resolve(&name) == "kept")
        }));
        assert!(outcome.result.is_err(), "strict result must remain gated");
    }

    #[test]
    fn fatal_recovery_diagnostics_are_reported_once() {
        let source = "(".repeat(rue_error::MAX_NESTING_DEPTH + 1);
        let snapshot = SourceSnapshot::single("fatal.rue", source).unwrap();
        let mut session = CompilerSession::new();
        let errors = session.update(&snapshot).into_result().unwrap_err();
        assert_eq!(
            errors.len(),
            1,
            "fatal syntax diagnostics must not duplicate"
        );
        assert!(matches!(
            errors.first().map(|error| &error.kind),
            Some(ErrorKind::NestingLimitExceeded { .. })
        ));
    }

    #[test]
    fn work_uses_utf8_bytes_and_successful_lexer_token_vectors() {
        let valid = "fn main() { // café\n}";
        let FileParseOutcome {
            result,
            tokens,
            work,
            ..
        } = parse_file(
            SourceView::new("valid.rue", valid, FileId::new(1)),
            ThreadedRodeo::new(),
            rue_parser::syntax::SyntaxMode::Off,
            None,
        );
        result.unwrap();
        assert!(
            tokens.parser_reused_allocation(),
            "the parser must return the lexer's original token allocation"
        );
        assert!(valid.len() > valid.chars().count());
        assert_eq!(work.lexed_bytes, valid.len());
        assert_eq!(work.tokens, 7);
        assert_eq!(work.parser_invocations, 1);

        let parse_error = "fn broken( {";
        let FileParseOutcome {
            result,
            tokens,
            work,
            ..
        } = parse_file(
            SourceView::new("parse.rue", parse_error, FileId::new(2)),
            ThreadedRodeo::new(),
            rue_parser::syntax::SyntaxMode::Off,
            None,
        );
        assert!(result.is_err());
        assert!(
            tokens.parser_reused_allocation(),
            "parse diagnostics must return the lexer's original token allocation"
        );
        assert_eq!(work.lexed_bytes, parse_error.len());
        assert_eq!(work.tokens, 5);
        assert_eq!(work.parser_invocations, 1);

        let lex_error = "kept_name $";
        let FileParseOutcome { result, work, .. } = parse_file(
            SourceView::new("lex.rue", lex_error, FileId::new(3)),
            ThreadedRodeo::new(),
            rue_parser::syntax::SyntaxMode::Off,
            None,
        );
        assert!(result.is_err());
        assert_eq!(work.lexed_bytes, lex_error.len());
        assert_eq!(work.tokens, 2);
        assert_eq!(work.parser_invocations, 1);
    }
}
