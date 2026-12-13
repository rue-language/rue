macro_rules! register_semantic_semantic_nucleus {
    ($module_store_for_semantic_nucleus:ident, $lookup_imports_for_semantic_nucleus:ident, $artifacts_for_semantic_nucleus:ident, $declaration_memo_retention:ident, $imports_for_semantic_nucleus:ident, $names_for_semantic_nucleus:ident, $parse_for_semantic_nucleus:ident, $produced_anonymous_for_semantic_nucleus:ident, $runtime:ident, $shells_for_semantic_nucleus:ident, $type_facts_for_semantic_nucleus:ident, $body_transaction_evaluator_for_semantic_nucleus:ident) => {{
$runtime
            .family_with_equality_and_evaluator(
                "compiler.semantic-nucleus",
                $declaration_memo_retention,
                |left: &crate::semantic_query_nucleus::SemanticNucleusValue,
                 right: &crate::semantic_query_nucleus::SemanticNucleusValue| left == right,
                move |context, family, key: &crate::semantic_query_nucleus::SemanticNucleusKey| {
                    use crate::semantic_query_nucleus::{
                        SemanticNucleusFailure as Failure, SemanticNucleusKey as Key,
                        SemanticNucleusValue as Value,
                    };

                    if let Key::DeferredRequirement(query) = key {
                        use crate::semantic_query_nucleus::DeferredRequirementProducer as Producer;
                        let configuration = query.producer.configuration().clone();
                        let projection = match &query.producer {
                            Producer::Declaration(producer) if producer.declaration.category
                                == crate::declaration_candidate::DeclarationCandidateCategory::ConstCandidate => {
                                context.query_registered(family, Key::ConstResolution(producer.clone()))?
                            }
                            Producer::Declaration(producer) => {
                                context.query_registered(family, Key::Signature(producer.clone()))?
                            }
                            Producer::Module(producer) => {
                                context.query_registered(family, Key::ModuleConformances(producer.clone()))?
                            }
                        };
                        let (dependency_source, anonymous_nominals) = match projection.outcome() {
                            rue_query::QueryOutcome::Success(Value::ConstResolution(
                                crate::semantic_query_nucleus::ConstResolutionProjection::Value {
                                    key, anonymous_nominals, ..
                                },
                            )) => (key.clone(), anonymous_nominals.clone()),
                            rue_query::QueryOutcome::Success(Value::Signature(signature)) => {
                                (signature.definition.clone(), signature.anonymous_nominals.clone())
                            }
                            rue_query::QueryOutcome::Success(Value::ModuleConformances(projection)) => {
                                let Producer::Module(producer) = &query.producer else {
                                    unreachable!("module projection has a module owner")
                                };
                                (crate::semantic_query_nucleus::module_conformances_source(&producer.module),
                                    projection.anonymous_nominals.clone())
                            }
                            rue_query::QueryOutcome::Success(Value::Failure(failure)) => {
                                return Ok(QueryOutput::success(Value::Failure(failure.clone()))
                                    .with_terminal_kind(QueryTerminalKind::Failure));
                            }
                            _ => unreachable!("deferred requirement owner returned the wrong projection"),
                        };
                            let mut provider = SemanticNucleusTypeProvider {
                                context,
                                family,
                                shells: &$shells_for_semantic_nucleus,
                                names: &$names_for_semantic_nucleus,
                                configuration: configuration.clone(),
                                substitutions: BTreeMap::new(),
                                value_substitutions: BTreeMap::new(),
                                deferred_value_parameters: BTreeMap::new(),
                                deferred_value_read: false,
                                anonymous_nominals: BTreeMap::new(),
                                dependency_source,
                                dependency_kind:
                                    rue_air::DeclarationTypeDependencyKind::Signature,
                                dependencies: BTreeSet::new(),
                                deferred_requirements: BTreeSet::new(),
                                ownership_properties: BTreeMap::new(),
                            };
                            if let Err(error) = provider
                                .merge_anonymous_projections(anonymous_nominals.as_ref())
                            {
                                match error {
                                    rue_air::SemanticProviderError::Failure(failure) => {
                                        return Ok(QueryOutput::success(Value::Failure(failure))
                                            .with_terminal_kind(QueryTerminalKind::Failure));
                                    }
                                    rue_air::SemanticProviderError::Abort(abort) => {
                                        return Err(abort);
                                    }
                                }
                            }
                            // Generic requirements are carried forward until
                            // the completed consumer has concrete arguments;
                            // inspecting their nominal shape here would
                            // recurse into the signature currently producing
                            // the requirement.
                            if matches!(query.gate.kind, crate::semantic_query_nucleus::DeferredRequirementKind::InterfaceBound { .. })
                                && SemanticNucleusTypeProvider::type_contains_unresolved_generic(
                                &query.gate.ty,
                            ) {
                                return Ok(QueryOutput::success(Value::DeferredRequirement));
                            }
                            let gate_type_name = deferred_gate_type_diagnostic_name(
                                context,
                                family,
                                &query.gate.ty,
                                &configuration,
                            )?;
                            let type_facts = $type_facts_for_semantic_nucleus
                                .get()
                                .ok_or(QueryAbort::ForeignRuntime)?;
                            let result = match &query.gate.kind {
                                crate::semantic_query_nucleus::DeferredRequirementKind::RequireDroppable => provider
                                    .type_carries_linear(&query.gate.ty)
                                    .map(|rejected| rejected.then(|| {
                                        rue_error::ErrorKind::ContainerElementIsLinear {
                                            ty: gate_type_name.clone(),
                                        }
                                    })),
                                crate::semantic_query_nucleus::DeferredRequirementKind::RequireTriviallyDroppable => provider
                                    .type_has_drop_glue(&type_facts, &query.gate.ty)
                                    .map(|rejected| rejected.then(|| {
                                        rue_error::ErrorKind::ContainerElementNotTriviallyDroppable {
                                            ty: gate_type_name.clone(),
                                            // Deferral only happens while a
                                            // declaration binds — never in a
                                            // body with a receiver — so the
                                            // gate guards a construction.
                                            shape: rue_error::ElementGateShape::Construction,
                                        }
                                    })),
                                crate::semantic_query_nucleus::DeferredRequirementKind::RequireTransferable => {
                                    let terminal = context.query_registered(
                                        &type_facts,
                                        crate::type_queries::TypeQueryKey {
                                            ty: crate::semantic_identity::type_instance_from_semantic(&query.gate.ty),
                                            configuration: configuration.clone(),
                                        },
                                    )?;
                                    let facts = match crate::revisioned_query_database::semantic::type_facts_from_terminal(&terminal) {
                                        Ok(facts) => facts,
                                        Err(failure) => {
                                            let failure = match failure {
                                                crate::type_queries::TypeQueryFailure::Unavailable(detail)
                                                | crate::type_queries::TypeQueryFailure::Invalid(detail) => Failure::Resolution(detail.clone()),
                                                crate::type_queries::TypeQueryFailure::Diagnostic(kind) => Failure::Diagnostic(kind.clone()),
                                            };
                                            return Ok(QueryOutput::success(Value::Failure(
                                                failure,
                                            ))
                                            .with_terminal_kind(QueryTerminalKind::Failure));
                                        }
                                    };
                                    Ok((!facts.transferable).then(|| {
                                        rue_error::ErrorKind::ComptimeEvaluationFailed {
                                            reason: facts.transfer_failure.as_deref().unwrap_or("type is not transferable across a thread boundary").to_owned(),
                                        }
                                    }))
                                }
                                // Interface-bound requirements are checked by
                                // the completed body consumer through the AIR
                                // adapter.  The deferred projection remains a
                                // transport fact and must not query Signature
                                // while Signature itself is being produced.
                                crate::semantic_query_nucleus::DeferredRequirementKind::InterfaceBound {
                                    callable,
                                    parameter_index,
                                } => {
                                    let anonymous_nominals = with_type_anonymous_nominals(
                                        context,
                                        family,
                                        &$produced_anonymous_for_semantic_nucleus,
                                        &query.gate.ty,
                                        &configuration,
                                        anonymous_nominals.clone(),
                                    )?;
                                    // The checker anchors its error in the
                                    // constructor's declaration; it is
                                    // reported where the argument was
                                    // applied instead: at the call the gate
                                    // recorded, or, when it recorded none (an
                                    // application in a signature), at the
                                    // declaration whose signature applies it.
                                    let source = &query.gate.source;
                                    let application = if source.start < source.end {
                                        Some((&source.declaration, Some((source.start, source.end))))
                                    } else if let Producer::Declaration(producer) = &query.producer {
                                        Some((&producer.declaration, None))
                                    } else {
                                        None
                                    };
                                    $body_transaction_evaluator_for_semantic_nucleus
                                        .get()
                                        .ok_or(QueryAbort::ForeignRuntime)?
                                        .check_interface_bound(
                                            context,
                                            configuration.clone(),
                                            callable,
                                            *parameter_index as usize,
                                            &query.gate.ty,
                                            anonymous_nominals.as_ref(),
                                            application,
                                        )
                                }
                            };
                            let value = match result {
                                Ok(Some(kind)) => Value::Failure(Failure::DeferredRequirement {
                                    kind,
                                    gate: query.gate.clone(),
                                }),
                                Ok(None) => Value::DeferredRequirement,
                                Err(rue_air::SemanticProviderError::Failure(failure)) => {
                                    Value::Failure(failure)
                                }
                                Err(rue_air::SemanticProviderError::Abort(abort)) => {
                                    return Err(abort)
                                }
                            };
                        let kind = if matches!(value, Value::Failure(_)) {
                            QueryTerminalKind::Failure
                        } else {
                            QueryTerminalKind::Success
                        };
                        return Ok(QueryOutput::success(value).with_terminal_kind(kind));
                    }

                    if let Key::ProgramConformances(configuration) = key {
                        context.input(program_root_input())?;
                        let view = module_input_view(&$module_store_for_semantic_nucleus, context.revision())?;
                        let mut pending = BTreeSet::from([view.snapshot.source_revision().root().clone()]);
                        let mut visited = BTreeSet::new();
                        let mut assertions = Vec::new();
                        while let Some(module) = pending.pop_first() {
                            if !visited.insert(module.clone()) {
                                continue;
                            }
                            let parsed = context.query_registered(
                                &$parse_for_semantic_nucleus, ModuleQueryKey(module.clone()),
                            )?;
                            let rue_query::QueryOutcome::Success(ParseModuleValue { result: Ok(parsed), .. }) = parsed.outcome() else {
                                return Ok(QueryOutput::success(Value::Failure(Failure::Syntax(Arc::from(
                                    "conformance assertion module failed to parse",
                                )))).with_terminal_kind(QueryTerminalKind::Failure));
                            };
                            for import in parsed.imports() {
                                let binding = context.query_registered(
                                    &$lookup_imports_for_semantic_nucleus,
                                    LookupImportKey { module: module.clone(), specifier: Arc::from(import.specifier()) },
                                )?;
                                let rue_query::QueryOutcome::Success(LookupImportValue(Ok(binding))) = binding.outcome() else {
                                    return Ok(QueryOutput::success(Value::Failure(Failure::Resolution(Arc::from(
                                        "program conformance scope has an unresolved import",
                                    )))).with_terminal_kind(QueryTerminalKind::Failure));
                                };
                                let Some(target) = &binding.target else {
                                    return Err(QueryAbort::Canceled);
                                };
                                pending.insert(target.clone());
                            }
                            let resolved = context.query_registered(family, Key::ModuleConformances(
                                crate::semantic_query_nucleus::ModuleSemanticQueryKey { module, configuration: configuration.clone() },
                            ))?;
                            match resolved.outcome() {
                                rue_query::QueryOutcome::Success(Value::ModuleConformances(values)) => assertions.extend(values.assertions.iter().cloned()),
                                rue_query::QueryOutcome::Success(Value::Failure(failure)) => {
                                    return Ok(QueryOutput::success(Value::Failure(failure.clone())).with_terminal_kind(QueryTerminalKind::Failure));
                                }
                                _ => unreachable!("ModuleConformances publishes assertions or a typed failure"),
                            }
                        }
                        return Ok(QueryOutput::success(Value::ProgramConformances(assertions.into())));
                    }

                    // The per-module queries have no declaration shell: a
                    // freestanding conformance assertion is a bodiless fact
                    // with no identity (spec 6.8:11), resolved per module.
                    let Some(declaration) = key.declaration() else {
                        let Key::ModuleConformances(query) = key else {
                            unreachable!("only per-module nucleus keys have no declaration")
                        };
                        let parsed_module = context.query_registered(
                            &$parse_for_semantic_nucleus,
                            ModuleQueryKey(query.module.clone()),
                        )?;
                        let rue_query::QueryOutcome::Success(parsed_module) =
                            parsed_module.outcome()
                        else {
                            unreachable!("ParseModule publishes typed values")
                        };
                        let value = match &parsed_module.result {
                            Err(_) => Value::Failure(Failure::Syntax(Arc::from(
                                "conformance assertion module failed to parse",
                            ))),
                            Ok(parsed) => {
                                let mut provider = SemanticNucleusTypeProvider {
                                    context,
                                    family,
                                    shells: &$shells_for_semantic_nucleus,
                                    names: &$names_for_semantic_nucleus,
                                    configuration: query.configuration.clone(),
                                    substitutions: BTreeMap::new(),
                                    value_substitutions: BTreeMap::new(),
                                    deferred_value_parameters: BTreeMap::new(),
                                    deferred_value_read: false,
                                    anonymous_nominals: BTreeMap::new(),
                                    dependency_source:
                                        crate::semantic_query_nucleus::module_conformances_source(
                                            &query.module,
                                        ),
                                    dependency_kind:
                                        rue_air::DeclarationTypeDependencyKind::Signature,
                                    dependencies: BTreeSet::new(),
                                    deferred_requirements: BTreeSet::new(),
                                    ownership_properties: BTreeMap::new(),
                                };
                                match resolve_module_conformances(
                                    &mut provider,
                                    &query.module,
                                    parsed,
                                ) {
                                    Ok(assertions) => Value::ModuleConformances(
                                        crate::semantic_query_nucleus::ModuleConformanceProjection {
                                            assertions: assertions.into(),
                                            anonymous_nominals: provider.anonymous_nominals.into_values().collect::<Vec<_>>().into(),
                                            deferred_requirements: provider.deferred_requirements.into_iter().collect::<Vec<_>>().into(),
                                        },
                                    ),
                                    Err(ResolveSemanticSignatureError::Abort(QueryAbort::Cycle(
                                        nodes,
                                    ))) => Value::Failure(Failure::Cycle(
                                        semantic_nucleus_cycle_names(&nodes),
                                    )),
                                    Err(ResolveSemanticSignatureError::Abort(abort)) => {
                                        return Err(abort);
                                    }
                                    Err(ResolveSemanticSignatureError::Failure(failure)) => {
                                        Value::Failure(*failure)
                                    }
                                }
                            }
                        };
                        let kind = if matches!(value, Value::Failure(_)) {
                            QueryTerminalKind::Failure
                        } else {
                            QueryTerminalKind::Success
                        };
                        return Ok(QueryOutput::success(value).with_terminal_kind(kind));
                    };
                    let shell = context.query_registered(
                        &$shells_for_semantic_nucleus,
                        DeclarationShellQueryKey(declaration.clone()),
                    )?;
                    let rue_query::QueryOutcome::Success(shell) = shell.outcome() else {
                        unreachable!("DeclarationShell publishes typed values")
                    };
                    let shell = match shell {
                        DeclarationShellQueryValue::Available(shell) => shell,
                        DeclarationShellQueryValue::Failure(failure) => {
                            let value = Value::Failure(Failure::Shell(Arc::from(format!(
                                "{failure:?}"
                            ))));
                            return Ok(QueryOutput::success(value)
                                .with_terminal_kind(QueryTerminalKind::Failure));
                        }
                    };
                    let value = match key {
                        Key::ModuleConformances(_) | Key::ProgramConformances(_) => {
                            unreachable!("per-module nucleus keys are answered before the shell")
                        }
                        #[cfg(test)]
                        Key::EngineCycleProbe(_) => {
                            let _ = context.query_registered(family, key.clone())?;
                            unreachable!("engine cycle probe must abort before publication")
                        }
                        Key::Identity(query) => {
                            if query.declaration.category
                                == crate::declaration_candidate::DeclarationCandidateCategory::Destructor
                            {
                                let checked = context.query_registered(
                                    family,
                                    Key::Signature(query.clone()),
                                )?;
                                let rue_query::QueryOutcome::Success(checked) = checked.outcome()
                                else {
                                    unreachable!("SemanticNucleus publishes typed values")
                                };
                                match checked {
                                    Value::Failure(failure) => {
                                        return Ok(QueryOutput::success(Value::Failure(
                                            failure.clone(),
                                        ))
                                        .with_terminal_kind(QueryTerminalKind::Failure));
                                    }
                                    Value::Signature(_) => {}
                                    _ => {
                                        let value = Value::Failure(Failure::Resolution(Arc::from(
                                            "destructor validity returned the wrong projection",
                                        )));
                                        return Ok(QueryOutput::success(value)
                                            .with_terminal_kind(QueryTerminalKind::Failure));
                                    }
                                }
                            }
                            if let Some(identity) =
                                crate::semantic_query_nucleus::direct_identity(shell)
                            {
                                Value::Identity(identity)
                            } else {
                                let resolved = context.query_registered(
                                    family,
                                    Key::ConstResolution(query.clone()),
                                )?;
                                let rue_query::QueryOutcome::Success(resolved) =
                                    resolved.outcome()
                                else {
                                    unreachable!("SemanticNucleus publishes typed values")
                                };
                                match resolved {
                                    Value::ConstResolution(
                                        crate::semantic_query_nucleus::ConstResolutionProjection::Value {
                                            key,
                                            ..
                                        }
                                        | crate::semantic_query_nucleus::ConstResolutionProjection::ModuleBinding {
                                            key,
                                            ..
                                        },
                                    ) => Value::Identity(
                                        crate::semantic_query_nucleus::DeclarationIdentityProjection {
                                            key: key.clone(),
                                            is_public: shell.is_public,
                                        },
                                    ),
                                    Value::Failure(failure) => Value::Failure(failure.clone()),
                                    _ => Value::Failure(Failure::Resolution(Arc::from(
                                        "const identity dependency returned the wrong projection",
                                    ))),
                                }
                            }
                        }
                        Key::Signature(query) => {
                            if query.declaration.category
                                == crate::declaration_candidate::DeclarationCandidateCategory::Destructor
                            {
                                let named_types = context.query_registered(
                                    &$names_for_semantic_nucleus,
                                    LookupNameKey {
                                        module: query.declaration.module.clone(),
                                        namespace: DefinitionNamespace::ModuleItem,
                                        name: query.declaration.name.clone(),
                                    },
                                )?;
                                let rue_query::QueryOutcome::Success(LookupNameValue(named_types)) =
                                    named_types.outcome()
                                else {
                                    unreachable!("LookupName publishes typed values")
                                };
                                let named_types = match named_types {
                                    Ok(named_types) => named_types,
                                    Err(failure) => {
                                        let value = Value::Failure(Failure::Resolution(Arc::from(
                                            format!("{failure:?}"),
                                        )));
                                        return Ok(QueryOutput::success(value)
                                            .with_terminal_kind(QueryTerminalKind::Failure));
                                    }
                                };
                                if !named_types
                                    .iter()
                                    .any(|fact| fact.kind == DefinitionKind::Struct)
                                {
                                    let value = Value::Failure(Failure::Diagnostic(
                                        rue_air::declaration_validation::destructor_unknown_type(
                                            &query.declaration.name,
                                        ),
                                    ));
                                    return Ok(QueryOutput::success(value)
                                        .with_terminal_kind(QueryTerminalKind::Failure));
                                }

                                let destructors = context.query_registered(
                                    &$names_for_semantic_nucleus,
                                    LookupNameKey {
                                        module: query.declaration.module.clone(),
                                        namespace: DefinitionNamespace::Destructor,
                                        name: query.declaration.name.clone(),
                                    },
                                )?;
                                let rue_query::QueryOutcome::Success(LookupNameValue(destructors)) =
                                    destructors.outcome()
                                else {
                                    unreachable!("LookupName publishes typed values")
                                };
                                let destructors = match destructors {
                                    Ok(destructors) => destructors,
                                    Err(failure) => {
                                        let value = Value::Failure(Failure::Resolution(Arc::from(
                                            format!("{failure:?}"),
                                        )));
                                        return Ok(QueryOutput::success(value)
                                            .with_terminal_kind(QueryTerminalKind::Failure));
                                    }
                                };
                                if destructors
                                    .iter()
                                    .filter(|fact| fact.kind == DefinitionKind::Destructor)
                                    .nth(1)
                                    .is_some()
                                {
                                    let mut duplicate = query.declaration.clone();
                                    duplicate.duplicate_discriminator = 1;
                                    let value = Value::Failure(
                                        Failure::DiagnosticAtDeclaration {
                                            kind: rue_air::declaration_validation::duplicate_destructor(
                                                &query.declaration.name,
                                            ),
                                            declaration: duplicate,
                                        },
                                    );
                                    return Ok(QueryOutput::success(value)
                                        .with_terminal_kind(QueryTerminalKind::Failure));
                                }
                            }
                            context.check_canceled()?;
                            let parsed_module = context.query_registered(
                                &$parse_for_semantic_nucleus,
                                ModuleQueryKey(query.declaration.module.clone()),
                            )?;
                            let rue_query::QueryOutcome::Success(parsed_module) =
                                parsed_module.outcome()
                            else {
                                unreachable!("ParseModule publishes typed values")
                            };
                            let parsed = match &parsed_module.result {
                                Ok(module) => crate::semantic_query_nucleus::project_semantic_signature(
                                    module,
                                    &query.declaration,
                                ),
                                Err(_) => Err(Arc::from(
                                    "declaration signature module failed to parse",
                                )),
                            };
                            context.check_canceled()?;
                            match parsed {
                                Err(failure) => Value::Failure(Failure::Syntax(failure)),
                                Ok(parsed) => {
                                            if let crate::semantic_query_nucleus::ParsedSemanticSignature::Callable {
                                                parameters,
                                                ..
                                            } = &parsed
                                                && let Some((kind, ordinal)) = rue_air::declaration_validation::duplicate_parameter_with_ordinal(
                                                    parameters.iter().map(|parameter| parsed.symbol(parameter.name)),
                                                )
                                            {
                                                return Ok(QueryOutput::success(Value::Failure(
                                                    Failure::DiagnosticAtParameter {
                                                        kind,
                                                        ordinal: ordinal as u32,
                                                    },
                                                ))
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                            }
                                            if matches!(
                                                query.declaration.category,
                                                crate::declaration_candidate::DeclarationCandidateCategory::Function
                                                    | crate::declaration_candidate::DeclarationCandidateCategory::ExternFunction
                                            ) && let Some(kind) = rue_air::declaration_validation::reserved_function_name(
                                                &query.declaration.name,
                                            ) {
                                                return Ok(QueryOutput::success(Value::Failure(
                                                    Failure::Diagnostic(kind),
                                                ))
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                            }
                                            // A user nominal may not take a
                                            // type-name spelling the compiler
                                            // injects (spec 6.0:3). The check
                                            // rides beside the reserved
                                            // function names so both refusals
                                            // are raised at declaration
                                            // registration, before any
                                            // reference resolves against the
                                            // shadowed builtin (RUE-1989).
                                            if matches!(
                                                query.declaration.category,
                                                crate::declaration_candidate::DeclarationCandidateCategory::Struct
                                                    | crate::declaration_candidate::DeclarationCandidateCategory::Enum
                                            ) && let Some(kind) = rue_air::declaration_validation::reserved_type_name(
                                                &query.declaration.name,
                                            ) {
                                                return Ok(QueryOutput::success(Value::Failure(
                                                    Failure::Diagnostic(kind),
                                                ))
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                            }
                                            let mut substitutions = BTreeMap::new();
                                            // `Self` names the enclosing
                                            // nominal wherever a type is
                                            // expected (spec 6.4:18). A
                                            // member declaration binds it to
                                            // its owner below; a nominal's own
                                            // signature -- its field and
                                            // variant-payload types -- binds it
                                            // to the nominal being declared, so
                                            // `next: ptr mut Self` resolves
                                            // through the same substitution
                                            // hook as a method parameter
                                            // (RUE-2223).
                                            if query.declaration.owner.is_none()
                                                && matches!(
                                                    query.declaration.category,
                                                    crate::declaration_candidate::DeclarationCandidateCategory::Struct
                                                        | crate::declaration_candidate::DeclarationCandidateCategory::Enum
                                                )
                                                && let Some(identity) =
                                                    crate::semantic_query_nucleus::direct_identity(shell)
                                            {
                                                substitutions.insert(
                                                    Arc::from("Self"),
                                                    crate::durable_semantics::DurableType::Nominal(identity.key),
                                                );
                                            }
                                            if let Some(owner) = &query.declaration.owner {
                                                let owner_candidate = crate::declaration_candidate::DeclarationCandidateKey {
                                                    module: query.declaration.module.clone(),
                                                    category: owner.category,
                                                    name: owner.name.clone(),
                                                    owner: None,
                                                    duplicate_discriminator: 0,
                                                };
                                                let owner = context.query_registered(
                                                    family,
                                                    Key::Identity(crate::semantic_query_nucleus::DeclarationSemanticQueryKey {
                                                        declaration: owner_candidate,
                                                        configuration: query.configuration.clone(),
                                                    }),
                                                )?;
                                                let rue_query::QueryOutcome::Success(owner) = owner.outcome() else {
                                                    unreachable!("SemanticNucleus publishes typed values")
                                                };
                                                if let Value::Identity(owner) = owner {
                                                    substitutions.insert(
                                                        Arc::from("Self"),
                                                        crate::durable_semantics::DurableType::Nominal(owner.key.clone()),
                                                    );
                                                }
                                            }
                                            let dependency_source = crate::semantic_query_nucleus::direct_identity(shell)
                                                .expect("signature shell has a direct identity")
                                                .key;
                                            let mut provider = SemanticNucleusTypeProvider {
                                                context,
                                                family,
                                                shells: &$shells_for_semantic_nucleus,
                                                names: &$names_for_semantic_nucleus,
                                                configuration: query.configuration.clone(),
                                                substitutions,
                                                value_substitutions: BTreeMap::new(),
                                                deferred_value_parameters: BTreeMap::new(),
                                                deferred_value_read: false,
                                                anonymous_nominals: BTreeMap::new(),
                                                dependency_source,
                                                dependency_kind: rue_air::DeclarationTypeDependencyKind::Signature,
                                                dependencies: BTreeSet::new(),
                                                deferred_requirements: BTreeSet::new(),
                                                ownership_properties: BTreeMap::new(),
                                            };
                                            match resolve_parsed_semantic_signature(
                                                &mut provider,
                                                &query.declaration.module,
                                                &parsed,
                                            ) {
                                                Ok(signature) => {
                                                    Value::Signature(
                                                        crate::semantic_query_nucleus::ResolvedDeclarationSignature {
                                                            definition: provider.dependency_source.clone(),
                                                            signature,
                                                            callable_type_syntax: parsed
                                                                .callable_type_syntax(),
                                                            anonymous_nominals: provider
                                                                .anonymous_nominals
                                                                .values()
                                                                .cloned()
                                                                .collect::<Vec<_>>()
                                                                .into(),
                                                            dependencies: provider
                                                                .dependencies
                                                                .iter()
                                                                .cloned()
                                                                .collect::<Vec<_>>()
                                                                .into(),
                                                            deferred_requirements: provider
                                                                .deferred_requirements
                                                                .iter()
                                                                .cloned()
                                                                .collect::<Vec<_>>()
                                                                .into(),
                                                        },
                                                    )
                                                }
                                                Err(ResolveSemanticSignatureError::Abort(
                                                    QueryAbort::Cycle(nodes),
                                                )) => Value::Failure(Failure::SignatureReentry {
                                                    signature: provider.dependency_source.clone(),
                                                    cycle: semantic_nucleus_cycle_names(&nodes),
                                                }),
                                                Err(ResolveSemanticSignatureError::Abort(abort)) => {
                                                    return Err(abort)
                                                }
                                                Err(ResolveSemanticSignatureError::Failure(failure)) => {
                                                    Value::Failure(*failure)
                                                }
                                            }
                                }
                            }
                        }
                        Key::NominalWellFormedness(query) => {
                            let identity = crate::semantic_query_nucleus::direct_identity(shell)
                                .expect("nominal well-formedness has a direct identity");
                            let mut provider = SemanticNucleusTypeProvider {
                                context,
                                family,
                                shells: &$shells_for_semantic_nucleus,
                                names: &$names_for_semantic_nucleus,
                                configuration: query.configuration.clone(),
                                substitutions: BTreeMap::new(),
                                value_substitutions: BTreeMap::new(),
                                deferred_value_parameters: BTreeMap::new(),
                                deferred_value_read: false,
                                anonymous_nominals: BTreeMap::new(),
                                dependency_source: identity.key.clone(),
                                dependency_kind:
                                    rue_air::DeclarationTypeDependencyKind::Signature,
                                dependencies: BTreeSet::new(),
                                deferred_requirements: BTreeSet::new(),
                                ownership_properties: BTreeMap::new(),
                            };
                            match provider
                                .validate_nominal_well_formedness(query.declaration.clone())
                            {
                                Ok(()) => Value::NominalWellFormedness,
                                Err(rue_air::SemanticProviderError::Failure(failure)) => {
                                    Value::Failure(failure)
                                }
                                Err(rue_air::SemanticProviderError::Abort(abort)) => {
                                    return Err(abort);
                                }
                            }
                        }
                        Key::DeferredRequirement(_) => unreachable!("deferred requirements are evaluated before declaration dispatch"),
                        Key::ConstResolution(query) => {
                            let named = context.query_registered(
                                &$names_for_semantic_nucleus,
                                LookupNameKey {
                                    module: query.declaration.module.clone(),
                                    namespace: DefinitionNamespace::ModuleItem,
                                    name: query.declaration.name.clone(),
                                },
                            )?;
                            let rue_query::QueryOutcome::Success(LookupNameValue(named)) =
                                named.outcome()
                            else {
                                unreachable!("LookupName publishes typed values")
                            };
                            let named = match named {
                                Ok(named) => named,
                                Err(failure) => {
                                    let value = Value::Failure(Failure::Resolution(Arc::from(
                                        format!("{failure:?}"),
                                    )));
                                    return Ok(QueryOutput::success(value)
                                        .with_terminal_kind(QueryTerminalKind::Failure));
                                }
                            };
                            let const_count = named
                                .iter()
                                .filter(|fact| fact.kind == DefinitionKind::Const)
                                .count();
                            if const_count > 1 {
                                let value = Value::Failure(Failure::Diagnostic(
                                    rue_air::declaration_validation::duplicate_constant(
                                        &query.declaration.name,
                                    ),
                                ));
                                return Ok(QueryOutput::success(value)
                                    .with_terminal_kind(QueryTerminalKind::Failure));
                            }
                            if let Some(kind) =
                                rue_air::declaration_validation::const_cross_kind_collision(
                                    &query.declaration.name,
                                    const_count == 1,
                                    named.iter().any(|fact| fact.kind != DefinitionKind::Const),
                                )
                            {
                                let value = Value::Failure(Failure::Diagnostic(kind));
                                return Ok(QueryOutput::success(value)
                                    .with_terminal_kind(QueryTerminalKind::Failure));
                            }
                            let artifact = context.query_registered(
                                &$artifacts_for_semantic_nucleus,
                                DeclarationBodyPlanQueryKey(query.declaration.clone()),
                            )?;
                            let rue_query::QueryOutcome::Success(artifact) = artifact.outcome()
                            else {
                                unreachable!("DeclarationBodyPlanArtifacts publishes typed values")
                            };
                            match artifact {
                                DeclarationBodyPlanArtifactsValue::Failure(failure) => {
                                    Value::Failure(candidate_rir_semantic_failure(failure))
                                }
                                DeclarationBodyPlanArtifactsValue::Available(artifact) => {
                                    let const_identity = crate::semantic_query_nucleus::classified_const_identity(shell, false);
                                    let program_key = crate::body_query::DurableComptimeProgramKey {
                                        declaration: const_identity.key.clone(),
                                        configuration: query.configuration.clone(),
                                    };
                                    let core = match crate::body_query::OwnedComptimeProgramCore::from_const_body_plan_without_imports(
                                        crate::body_query::DurableComptimeProgramPlan {
                                            key: program_key.clone(),
                                            candidate: query.declaration.clone(),
                                        },
                                        artifact,
                                        || context.check_canceled(),
                                    ) {
                                        Ok(core) => core,
                                        Err(crate::body_query::ComptimeProgramProjectionFailure::NotConst { .. }) => {
                                                return Ok(QueryOutput::success(Value::Failure(
                                                    Failure::Resolution(Arc::from(
                                                        "constant candidate artifact has a non-constant root",
                                                    )),
                                                ))
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                        }
                                        Err(crate::body_query::ComptimeProgramProjectionFailure::Materialization(
                                            failure,
                                        )) => match semantic_materialization_failure(failure) {
                                            Ok(failure) => {
                                                return Ok(QueryOutput::success(
                                                    Value::Failure(failure),
                                                )
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                            }
                                            Err(abort) => return Err(abort),
                                        },
                                        Err(failure) => {
                                            return Ok(QueryOutput::success(Value::Failure(
                                                Failure::Resolution(Arc::from(format!(
                                                    "{failure:?}"
                                                ))),
                                            ))
                                            .with_terminal_kind(QueryTerminalKind::Failure));
                                        }
                                            };
                                    let Some((init, declared_type, _root)) =
                                        core.const_root()
                                    else {
                                        unreachable!("const core validated its root kind");
                                    };
                                    let initializer_span = core.rir.get(init).span;
                                    let diagnostic_at_initializer = |kind| {
                                        Failure::DiagnosticAtProducerRange {
                                            kind,
                                            producer: query.declaration.clone(),
                                            start: initializer_span.start,
                                            end: initializer_span.end,
                                            help: None,
                                            note: None,
                                        }
                                    };
                                    let provider = SemanticNucleusTypeProvider {
                                                context,
                                                family,
                                                shells: &$shells_for_semantic_nucleus,
                                                names: &$names_for_semantic_nucleus,
                                                configuration: query.configuration.clone(),
                                                substitutions: BTreeMap::new(),
                                                value_substitutions: BTreeMap::new(),
                                                deferred_value_parameters: BTreeMap::new(),
                                                deferred_value_read: false,
                                                anonymous_nominals: BTreeMap::new(),
                                                dependency_source: const_identity.key.clone(),
                                                dependency_kind: rue_air::DeclarationTypeDependencyKind::DeclaredType,
                                                dependencies: BTreeSet::new(),
                                                deferred_requirements: BTreeSet::new(),
                                                ownership_properties: BTreeMap::new(),
                                            };
                                    let session = crate::durable_comptime::DurableComptimeSession::new(
                                        const_identity.key.clone(),
                                        query.declaration.clone(),
                                                    )
                                    .expect("validated durable const session identity");
                                    let mut authority = DurableComptimeRootAuthority {
                                        provider,
                                        imports: $imports_for_semantic_nucleus.clone(),
                                        session,
                                        foreign: DurableComptimeForeignQueryAuthority {
                                            context,
                                            semantic_nucleus: family,
                                            declaration_body_plan_artifacts:
                                                &$artifacts_for_semantic_nucleus,
                                            configuration: &query.configuration,
                                        },
                                        own_producer: crate::StableProducerId::Definition(
                                            const_identity.key.clone(),
                                        ),
                                    };
                                    let mut frame = authority
                                        .session
                                        .admit_const_root(core.clone(), None)
                                        .expect("const root program must register once");
                                    // Resolve the declaration annotation once through the keyed
                                    // registered program.  The same owned result is used both as
                                    // AIR's expected-result hint and for the post-evaluation
                                    // declaration check; this avoids re-pairing a dense syntax
                                    // reference with a separate evaluation arena.
                                    let declared_type_resolution = declared_type.as_ref().map(|syntax| {
                                        let mut services =
                                            crate::durable_comptime::DurableComptimeServices::new(
                                                &mut authority,
                                            );
                                        services.resolve_type_syntax(&program_key, *syntax)
                                    });
                                    let expected_type = declared_type_resolution
                                        .as_ref()
                                        .and_then(|result| result.as_ref().ok())
                                        .cloned();
                                            if matches!(
                                                expected_type,
                                                Some(crate::durable_semantics::DurableType::Slice { .. })
                                            ) {
                                                return Ok(QueryOutput::success(Value::Failure(
                                                    Failure::Diagnostic(
                                                        rue_error::ErrorKind::SliceEscapesScope,
                                                    ),
                                                ))
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                            }
                                            // A callback is second-class (ADR-0096,
                                            // 6.1:47): a `const` cannot hold one.
                                            if matches!(
                                                expected_type,
                                                Some(crate::durable_semantics::DurableType::Function { .. })
                                            ) {
                                                return Ok(QueryOutput::success(Value::Failure(
                                                    Failure::Diagnostic(
                                                        rue_error::ErrorKind::FnTypeOutsideParameter {
                                                            position: "a `const`".to_owned(),
                                                        },
                                                    ),
                                                ))
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                            }
                                    let core = match crate::body_query::OwnedComptimeProgramCore::finalize_imports(
                                        core,
                                        || context.check_canceled(),
                                    ) {
                                        Ok(core) => core,
                                        Err(crate::body_query::ComptimeProgramProjectionFailure::Materialization(
                                            failure,
                                        )) => match semantic_materialization_failure(failure) {
                                            Ok(failure) => {
                                                return Ok(QueryOutput::success(
                                                    Value::Failure(failure),
                                                )
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                            }
                                            Err(abort) => return Err(abort),
                                        },
                                        Err(failure) => {
                                            return Ok(QueryOutput::success(Value::Failure(
                                                Failure::Resolution(Arc::from(format!(
                                                    "{failure:?}"
                                                ))),
                                            ))
                                            .with_terminal_kind(QueryTerminalKind::Failure));
                                        }
                                    };
                                    authority
                                        .session
                                        .finalize_registered_imports(&core)
                                        .expect("const root registry must retain the finalized core authority");
                                    frame.expected_result = expected_type.clone().map(Into::into);
                                    let mut env = rue_air::ComptimeEnv::<
                                        EvaluatedSemanticConst,
                                        crate::durable_comptime::DurableComptimeType,
                                        crate::durable_comptime::DurableComptimeName,
                                        crate::durable_comptime::DurableComptimeFile,
                                        crate::durable_comptime::DurableComptimeIdentity,
                                    >::new();
                                    env.canonical_identity = Some(
                                        crate::durable_comptime::DurableComptimeIdentity::from(
                                            crate::StableProducerId::Definition(
                                                const_identity.key.clone(),
                                            ),
                                        ),
                                    );
                                    let (result, provider) = {
                                        let outcome = evaluate_durable_comptime_root(
                                            &mut authority,
                                            &[],
                                            frame,
                                            env,
                                        );
                                        let provider = authority.finish_root();
                                        let result = match durable_comptime_root_result(outcome) {
                                            Ok(result) => result,
                                            Err(failure) => return Ok(QueryOutput::failure(failure)),
                                        };
                                        (result, provider)
                                    };
                                            match result {
                                                Ok(EvaluatedSemanticConst::Module(target)) => {
                                                    if declared_type.is_some() {
                                                        Value::Failure(Failure::Resolution(
                                                            Arc::from(
                                                                "module binding cannot have a type annotation",
                                                            ),
                                                        ))
                                                    } else {
                                                        let identity = crate::semantic_query_nucleus::classified_const_identity(shell, true);
                                                        Value::ConstResolution(
                                                            crate::semantic_query_nucleus::ConstResolutionProjection::ModuleBinding {
                                                                key: identity.key,
                                                                target,
                                                            },
                                                        )
                                                    }
                                                }
                                                Ok(EvaluatedSemanticConst::Value(typed)) => {
                                                    let typed = Arc::unwrap_or_clone(typed);
                                                    // A float value that is still `comptime_float`
                                                    // is the literal's own exact decimal text: no
                                                    // operation has given it a width yet. That is
                                                    // the source literal spec 3.12:10 holds to the
                                                    // finite-range rule, exactly as the body path
                                                    // holds `let x: f32 = 1e39;`. Anything else
                                                    // already carries the width it was computed at
                                                    // and may legitimately be `inf` or `NaN`.
                                                    let float_initializer_is_literal = matches!(
                                                        typed.ty,
                                                        Some(crate::durable_semantics::DurableType::ComptimeFloat)
                                                    );
                                                    // An untyped integer literal, or an operation on
                                                    // untyped literals alone that defaulted to i32.
                                                    // Presentation only (RUE-2668).
                                                    let untyped_integer =
                                                        typed.ty.is_none() || typed.untyped_literal_origin;
                                                    let value = typed.value;
                                                    let resolved_type = match declared_type_resolution {
                                                        Some(Ok(ty)) => Ok(ty),
                                                        Some(Err(error)) => Err(error),
                                                        None if matches!(
                                                            value,
                                                            crate::durable_semantics::DurableConstValue::Type(_)
                                                                | crate::durable_semantics::DurableConstValue::Function(_)
                                                        ) => Ok(crate::durable_semantics::DurableType::ComptimeType),
                                                        None => {
                                                            let (init, _, _) = core
                                                                .const_root()
                                                                .expect("const core validated its root kind");
                                                            let inferred = suggested_const_type_name(
                                                                &value,
                                                                &query.declaration.module,
                                                                &core,
                                                                init,
                                                            );
                                                            return Ok(QueryOutput::success(Value::Failure(
                                                                Failure::DiagnosticWithHelp {
                                                                    kind: rue_error::ErrorKind::ConstMissingTypeAnnotation {
                                                                        name: query.declaration.name.to_string(),
                                                                    },
                                                                    help: Arc::from(format!(
                                                                        "add a type annotation: `const {}: {} = ...;`",
                                                                        query.declaration.name,
                                                                        inferred,
                                                                    )),
                                                                },
                                                            )).with_terminal_kind(QueryTerminalKind::Failure));
                                                        }
                                                    };
                                                    match resolved_type {
                                                        // A declared type that names the constant itself
                                                        // (`const K: [K; 1]`, `const K: K`) re-enters this
                                                        // query: the same E0461 cycle an initializer that
                                                        // reads itself reports (RUE-2636).
                                                        Err(rue_air::SemanticResolutionError::ProviderAbort(
                                                            QueryAbort::Cycle(nodes),
                                                        )) => Value::Failure(Failure::Cycle(
                                                            semantic_nucleus_cycle_names(&nodes),
                                                        )),
                                                        Err(rue_air::SemanticResolutionError::ProviderAbort(abort)) => return Err(abort),
                                                        Err(error) => match semantic_type_query_failure(error) {
                                                            ResolveSemanticSignatureError::Abort(QueryAbort::Cycle(nodes)) => {
                                                                Value::Failure(Failure::Cycle(
                                                                    semantic_nucleus_cycle_names(&nodes),
                                                                ))
                                                            }
                                                            ResolveSemanticSignatureError::Abort(abort) => return Err(abort),
                                                            ResolveSemanticSignatureError::Failure(failure) => Value::Failure(*failure),
                                                        },
                                                        Ok(ty) => {
                                                            // An integer literal is admitted where a float
                                                            // is expected (ADR-0065 §3): it becomes the
                                                            // float value nearest to it, exactly as the
                                                            // body path converts `let x: f64 = 3;`.
                                                            let value = crate::durable_comptime::durable_integer_as_float(&value, &ty)
                                                                .unwrap_or(value);
                                                            let compatible = typed.ty.as_ref().is_none_or(|found| {
                                                                found == &ty
                                                                    // `I32` here is also untyped integer arithmetic
                                                                    // (`1 + 2`) the evaluator defaulted: a float
                                                                    // declared type gives it no integer type to
                                                                    // take, and run time accepts it at f32/f64. A
                                                                    // negated literal (`-1`) already took the
                                                                    // declared float type in the evaluator.
                                                                    // A declared-i32 constant looks the same at
                                                                    // this point and is admitted too (RUE-2360).
                                                                    || (matches!(found, crate::durable_semantics::DurableType::ComptimeFloat | crate::durable_semantics::DurableType::I32)
                                                                        && matches!(ty, crate::durable_semantics::DurableType::F32 | crate::durable_semantics::DurableType::F64)
                                                                        && matches!(value, crate::durable_semantics::DurableConstValue::Float(_)))
                                                                    // A string literal's durable value is reconstructed through
                                                                    // each body's canonical builtin nominal registry. Compare the
                                                                    // trusted `str` classifier rather than pool-local Type IDs.
                                                                    || (crate::durable_comptime::is_durable_str_type(found)
                                                                        && crate::durable_comptime::is_durable_str_type(&ty)
                                                                        && matches!(value, crate::durable_semantics::DurableConstValue::String(_)))
                                                            })
                                                                && match (&ty, &value) {
                                                                // Integer range is the kernel's to decide:
                                                                // a width this table spelled itself would
                                                                // silently disagree with the body path the
                                                                // next time the kernel learns one.
                                                                (_, crate::durable_semantics::DurableConstValue::Integer(_)) => {
                                                                    crate::durable_comptime::durable_const_fits_type(&value, &ty)
                                                                }
                                                                (crate::durable_semantics::DurableType::Bool, crate::durable_semantics::DurableConstValue::Bool(_))
                                                                | (crate::durable_semantics::DurableType::Unit, crate::durable_semantics::DurableConstValue::Unit)
                                                                | (crate::durable_semantics::DurableType::ComptimeFloat, crate::durable_semantics::DurableConstValue::Float(_))
                                                                | (crate::durable_semantics::DurableType::ComptimeType, crate::durable_semantics::DurableConstValue::Type(_) | crate::durable_semantics::DurableConstValue::Function(_)) => true,
                                                                (crate::durable_semantics::DurableType::F32, crate::durable_semantics::DurableConstValue::Float(value)) => float_const_initializer_bits(value, rue_air::Type::F32, float_initializer_is_literal).is_some(),
                                                                (crate::durable_semantics::DurableType::F64, crate::durable_semantics::DurableConstValue::Float(value)) => float_const_initializer_bits(value, rue_air::Type::F64, float_initializer_is_literal).is_some(),
                                                                (_, crate::durable_semantics::DurableConstValue::String(_)) if crate::durable_comptime::is_durable_str_type(&ty) => true,
                                                                (_, crate::durable_semantics::DurableConstValue::Aggregate(_)) => {
                                                                    // The canonical AIR host has already performed the
                                                                    // pool-aware recursive shape/Copy check. Keep the
                                                                    // declaration projection from discarding that aggregate;
                                                                    // this final fit check only preserves its typed root and
                                                                    // shared resource invariant at the query boundary.
                                                                    crate::durable_comptime::durable_const_fits_type(&value, &ty)
                                                                }
                                                                _ => false,
                                                            };
                                                            if compatible {
                                                                let identity = crate::semantic_query_nucleus::classified_const_identity(shell, false);
                                                                Value::ConstResolution(crate::semantic_query_nucleus::ConstResolutionProjection::Value {
                                                                    key: identity.key,
                                                                    ty,
                                                                    value: Box::new(value),
                                                                    anonymous_nominals: provider
                                                                        .anonymous_nominals
                                                                        .values()
                                                                        .cloned()
                                                                        .collect::<Vec<_>>()
                                                                        .into(),
                                                                    dependencies: provider
                                                                        .dependencies
                                                                        .iter()
                                                                        .cloned()
                                                                        .collect::<Vec<_>>()
                                                                        .into(),
                                                                    deferred_requirements: provider
                                                                        .deferred_requirements
                                                                        .iter()
                                                                        .cloned()
                                                                        .collect::<Vec<_>>()
                                                                        .into(),
                                                                })
                                                            } else {
                                                                // The type the value already carries, when it
                                                                // is a scalar one: a typed constant (`A` with
                                                                // `const A: i8`), arithmetic on one, or a call's
                                                                // value at its callee's return type. Such a
                                                                // value is not a literal, so the mismatch is the
                                                                // body path's E0206 between the two types
                                                                // (`let k: i32 = a;` with `a: i8`), not E0800.
                                                                // Untyped float arithmetic the evaluator
                                                                // defaulted (`1.5 + 1.0` as f64) carries a type
                                                                // too and takes this wording, where run time
                                                                // words it from the literal's side (RUE-2360).
                                                                // Untyped integer arithmetic (`1 + 2`, `-7`)
                                                                // is told apart by its provenance flag and
                                                                // named `{integer}` below (RUE-2668).
                                                                let typed_scalar = typed.ty.as_ref().filter(|found| {
                                                                    *found != &ty
                                                                        && !crate::durable_comptime::durable_names_as_untyped_integer(&value, untyped_integer, Some(&ty))
                                                                        && (crate::durable_comptime::durable_int_width(found).is_some()
                                                                            || matches!(found, crate::durable_semantics::DurableType::Bool)
                                                                            // A float the evaluator computed at
                                                                            // its default width (`1.5 + 1.0` as
                                                                            // f64) is named only against another
                                                                            // float width; elsewhere the value
                                                                            // keeps the `comptime_float` wording.
                                                                            || (matches!(
                                                                                found,
                                                                                crate::durable_semantics::DurableType::F32
                                                                                    | crate::durable_semantics::DurableType::F64
                                                                            ) && matches!(
                                                                                ty,
                                                                                crate::durable_semantics::DurableType::F32
                                                                                    | crate::durable_semantics::DurableType::F64
                                                                            )))
                                                                });
                                                                let kind = match (&ty, &value, typed_scalar) {
                                                                    (_, _, Some(found)) => rue_error::ErrorKind::TypeMismatch {
                                                                        expected: durable_type_diagnostic_name(&ty),
                                                                        found: durable_type_diagnostic_name(found),
                                                                    },
                                                                    // An untyped literal that cannot take the
                                                                    // declared type at all reads as the body
                                                                    // path's inference reports it, with the
                                                                    // literal found: `let x: bool = 1;` is
                                                                    // "expected bool, found {integer}" and
                                                                    // `let x: i32 = 1.5;` is "expected i32,
                                                                    // found comptime_float". An operation on
                                                                    // untyped literals alone (`-7`, `3 + 4`)
                                                                    // reads the same, though it carries the
                                                                    // `i32` it defaulted to (RUE-2668).
                                                                    (_, crate::durable_semantics::DurableConstValue::Integer(_), None)
                                                                        if crate::durable_comptime::durable_names_as_untyped_integer(&value, untyped_integer, Some(&ty)) =>
                                                                    {
                                                                        rue_error::ErrorKind::TypeMismatch {
                                                                            expected: durable_type_diagnostic_name(&ty),
                                                                            found: "{integer}".to_owned(),
                                                                        }
                                                                    }
                                                                    (_, crate::durable_semantics::DurableConstValue::Float(_), None)
                                                                        if float_initializer_is_literal
                                                                            && !matches!(ty, crate::durable_semantics::DurableType::F32 | crate::durable_semantics::DurableType::F64) =>
                                                                    {
                                                                        rue_error::ErrorKind::TypeMismatch {
                                                                            expected: durable_type_diagnostic_name(&ty),
                                                                            found: "comptime_float".to_owned(),
                                                                        }
                                                                    }
                                                                    // One code for "does not fit", whatever
                                                                    // the sign: E0800, as spec 6.5:5 states
                                                                    // and the body path reports.
                                                                    (_, crate::durable_semantics::DurableConstValue::Integer(value), None)
                                                                        if crate::durable_comptime::durable_int_width(&ty).is_some() =>
                                                                    {
                                                                        rue_error::ErrorKind::LiteralOutOfRange {
                                                                            value: *value,
                                                                            ty: durable_type_diagnostic_name(&ty),
                                                                        }
                                                                    }
                                                                    (crate::durable_semantics::DurableType::F32
                                                                    | crate::durable_semantics::DurableType::F64,
                                                                    crate::durable_semantics::DurableConstValue::Float(text),
                                                                    None)
                                                                        if float_initializer_is_literal =>
                                                                    {
                                                                        rue_error::ErrorKind::TypeMismatch {
                                                                            expected: format!(
                                                                                "finite {} literal",
                                                                                durable_type_diagnostic_name(&ty)
                                                                            ),
                                                                            found: text.to_string(),
                                                                        }
                                                                    }
                                                                    _ => rue_error::ErrorKind::TypeMismatch {
                                                                        expected: durable_type_diagnostic_name(&ty),
                                                                        found: inferred_const_type_name(&value).to_owned(),
                                                                    },
                                                                };
                                                                let failure = if matches!(
                                                                    &kind,
                                                                    rue_error::ErrorKind::LiteralOutOfRange { .. }
                                                                ) {
                                                                    // The durable value has already been evaluated
                                                                    // against the declaration's type; retain its E0800
                                                                    // policy and project the initializer's source range.
                                                                    diagnostic_at_initializer(kind)
                                                                } else {
                                                                    Failure::Diagnostic(kind)
                                                                };
                                                                Value::Failure(failure)
                                                            }
                                                        }
                                                    }
                                                }
                                                Ok(EvaluatedSemanticConst::TargetEnum(_)) => {
                                                    Value::Failure(Failure::Resolution(Arc::from(
                                                        "target descriptor must be reduced by a declaration-time branch",
                                                    )))
                                                }
                                                Err(EvaluateSemanticConstError::Failure(failure)) => {
                                                    let failure = match *failure {
                                                        Failure::Diagnostic(
                                                            kind @ rue_error::ErrorKind::LiteralOutOfRange { .. },
                                                        ) => {
                                                            // Evaluation can discover an out-of-range
                                                            // operand before declaration compatibility.
                                                            diagnostic_at_initializer(kind)
                                                        }
                                                        failure => failure,
                                                    };
                                                    Value::Failure(failure)
                                                }
                                                Err(EvaluateSemanticConstError::Abort(QueryAbort::Cycle(nodes))) => {
                                                    Value::Failure(Failure::Cycle(
                                                        semantic_nucleus_cycle_names(&nodes),
                                                    ))
                                                }
                                                Err(EvaluateSemanticConstError::Abort(abort)) => return Err(abort),
                                            }
                                        }
                                    }
                                }
                        Key::AnonymousNominal(query) => {
                            let projected: Result<
                                Arc<[crate::durable_semantics::DurableAnonymousNominal]>,
                                Failure,
                            > = match &query.identity.producer {
                                crate::StableProducerId::Definition(key) => {
                                    if declaration_candidate_for_stable_key(key).as_ref()
                                        != Some(&query.producer.declaration)
                                    {
                                        Err(Failure::Resolution(Arc::from(
                                            "anonymous nominal producer identity mismatch",
                                        )))
                                    } else {
                                        let resolved = context.query_registered(
                                            family,
                                            Key::ConstResolution(query.producer.clone()),
                                        )?;
                                        let rue_query::QueryOutcome::Success(resolved) =
                                            resolved.outcome()
                                        else {
                                            unreachable!("SemanticNucleus publishes typed values")
                                        };
                                        match resolved {
                                            Value::ConstResolution(
                                                crate::semantic_query_nucleus::ConstResolutionProjection::Value {
                                                    anonymous_nominals,
                                                    ..
                                                },
                                            ) => Ok(anonymous_nominals.clone()),
                                            Value::Failure(failure) => Err(failure.clone()),
                                            _ => Err(Failure::Resolution(Arc::from(
                                                "anonymous nominal const producer returned the wrong projection",
                                            ))),
                                        }
                                    }
                                }
                                crate::StableProducerId::Function(function) => {
                                    let Some(key) = function_definition_key(function) else {
                                        let value = Value::Failure(Failure::Resolution(Arc::from(
                                            "anonymous nominal has an unsupported function producer",
                                        )));
                                        return Ok(QueryOutput::success(value)
                                            .with_terminal_kind(QueryTerminalKind::Failure));
                                    };
                                    if declaration_candidate_for_stable_key(key).as_ref()
                                        != Some(&query.producer.declaration)
                                    {
                                        Err(Failure::Resolution(Arc::from(
                                            "anonymous nominal producer identity mismatch",
                                        )))
                                    } else {
                                        let producer = context.query_registered(
                                            &$produced_anonymous_for_semantic_nucleus,
                                            crate::body_query::BodyQueryKey::new(
                                                (**function).clone(),
                                                query.producer.configuration.clone(),
                                            ),
                                        )?;
                                        let rue_query::QueryOutcome::Success(producer) =
                                            producer.outcome()
                                        else {
                                            unreachable!(
                                                "BodyProducedAnonymous publishes typed values"
                                            )
                                        };
                                        match producer {
                                            crate::body_query::ProducedAnonymous::Produced(
                                                produced,
                                            ) => Ok(produced.0.clone()),
                                            // The producer committed an
                                            // anchor-transport internal error;
                                            // fail closed rather than rescue the
                                            // identity (RUE-1089).
                                            crate::body_query::ProducedAnonymous::ProducerFailed(
                                                failure,
                                            ) => Err((**failure).clone()),
                                        }
                                    }
                                }
                            };
                            match projected {
                                Ok(projected) => {
                                    // Producer-nominal identity is exact: the
                                    // producer publishes this precise anchor
                                    // (transported from the frontend), so an exact
                                    // identity match is the only resolution.
                                    projected
                                        .iter()
                                        .find(|nominal| nominal.identity == query.identity)
                                        .cloned()
                                        .map(Value::AnonymousNominal)
                                        .unwrap_or_else(|| {
                                            Value::Failure(Failure::Resolution(Arc::from(
                                                "anonymous nominal producer did not publish the requested identity",
                                            )))
                                        })
                                }
                                Err(failure) => Value::Failure(failure),
                            }
                        }
                        Key::ComptimeCall(call) => {
                            let artifact = context.query_registered(
                                &$artifacts_for_semantic_nucleus,
                                DeclarationBodyPlanQueryKey(
                                    call.declaration.declaration.clone(),
                                ),
                            )?;
                            let rue_query::QueryOutcome::Success(artifact) = artifact.outcome()
                            else {
                                unreachable!("DeclarationBodyPlanArtifacts publishes typed values")
                            };
                            match artifact {
                                DeclarationBodyPlanArtifactsValue::Failure(failure) => {
                                    Value::Failure(candidate_rir_semantic_failure(failure))
                                }
                                DeclarationBodyPlanArtifactsValue::Available(artifact) => {
                                    let producer_key = crate::semantic_query_nucleus::direct_identity(shell)
                                        .expect("comptime call shell is callable")
                                        .key;
                                    let program_key = crate::body_query::DurableComptimeProgramKey {
                                        declaration: producer_key.clone(),
                                        configuration: call.declaration.configuration.clone(),
                                    };
                                    let core = match crate::body_query::OwnedComptimeProgramCore::from_callable_body_plan_without_imports(
                                        crate::body_query::DurableComptimeProgramPlan {
                                            key: program_key.clone(),
                                            candidate: call.declaration.declaration.clone(),
                                        },
                                        artifact,
                                        || context.check_canceled(),
                                    ) {
                                        Ok(core) => core,
                                        Err(crate::body_query::ComptimeProgramProjectionFailure::NotFunction { .. }) => {
                                                return Ok(QueryOutput::success(Value::Failure(
                                                    Failure::Resolution(Arc::from(
                                                        "comptime candidate artifact has a non-function root",
                                                    )),
                                                ))
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                        }
                                        Err(crate::body_query::ComptimeProgramProjectionFailure::Materialization(
                                            failure,
                                        )) => match semantic_materialization_failure(failure) {
                                            Ok(failure) => {
                                                return Ok(QueryOutput::success(Value::Failure(
                                                    failure,
                                                ))
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                            }
                                            Err(abort) => return Err(abort),
                                        },
                                        Err(failure) => {
                                            return Ok(QueryOutput::success(Value::Failure(
                                                Failure::Resolution(Arc::from(format!("{failure:?}"))),
                                            ))
                                            .with_terminal_kind(QueryTerminalKind::Failure));
                                        }
                                    };
                                    let Some(body) = core.callable().map(|callable| callable.body) else {
                                        unreachable!("callable core validated its root kind");
                                            };
                                            let signature = context.query_registered(
                                                family,
                                                Key::Signature(call.declaration.clone()),
                                            )?;
                                            let rue_query::QueryOutcome::Success(signature) =
                                                signature.outcome()
                                            else {
                                                unreachable!("SemanticNucleus publishes typed values")
                                            };
                                            let Value::Signature(signature) = signature else {
                                                let Value::Failure(failure) = signature else {
                                                    unreachable!("signature query returned the wrong projection")
                                                };
                                                return Ok(QueryOutput::success(Value::Failure(
                                                    failure.clone(),
                                                ))
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                            };
                                            let crate::semantic_query_nucleus::DeclarationSignatureProjection::Callable {
                                                parameters: callable_parameters,
                                                result: callable_result,
                                                ..
                                            } = &signature.signature else {
                                                return Ok(QueryOutput::success(Value::Failure(
                                                    Failure::Resolution(Arc::from(
                                                        "comptime call target is not callable",
                                                    )),
                                                )).with_terminal_kind(QueryTerminalKind::Failure));
                                            };
                                            let concrete_type_arguments = call
                                                .type_arguments
                                                .iter()
                                                .map(|(_, ty)| ty.clone())
                                                .collect::<Vec<_>>();
                                            let mut value_parameter_types =
                                                crate::durable_comptime::comptime_value_parameter_types(
                                                    callable_parameters,
                                                    &concrete_type_arguments,
                                                );
                                            let expected_type = substitute_durable_generics(
                                                callable_result,
                                                &concrete_type_arguments,
                                            );
                                            let substitutions = call
                                                .type_arguments
                                                .iter()
                                                .cloned()
                                                .collect::<BTreeMap<_, _>>();
                                            let value_substitutions = call
                                                .value_arguments
                                                .iter()
                                                .cloned()
                                                .collect::<BTreeMap<_, _>>();
                                            let producer = crate::durable_comptime::canonical_specialized_function_producer(
                                                &producer_key,
                                                &call.type_arguments,
                                                &call.value_arguments,
                                            )
                                            .expect("durable type/value arguments have canonical identities");
                                            let mut anonymous_dependencies = BTreeSet::new();
                                            for (_, ty) in call.type_arguments.iter() {
                                                collect_anonymous_nominal_type_dependencies(
                                                    ty,
                                                    &mut anonymous_dependencies,
                                                );
                                            }
                                            for (_, value) in call.value_arguments.iter() {
                                                collect_anonymous_nominal_value_dependencies(
                                                    value,
                                                    &mut anonymous_dependencies,
                                                );
                                            }
                                            let mut anonymous_nominals = BTreeMap::new();
                                            // A runtime caller lends the facts of
                                            // the nominals it is still producing;
                                            // asking their producer would wait on
                                            // the caller's own analysis (RUE-2590).
                                            for lent in call.lent_anonymous_nominals.iter() {
                                                if let Err(identity) =
                                                    crate::durable_semantics::merge_anonymous_nominal(
                                                        &mut anonymous_nominals,
                                                        lent,
                                                    )
                                                {
                                                    return Ok(QueryOutput::success(
                                                        Value::Failure(Failure::Resolution(
                                                            Arc::from(format!(
                                                                "conflicting durable anonymous facts for {identity:?}"
                                                            )),
                                                        )),
                                                    )
                                                    .with_terminal_kind(QueryTerminalKind::Failure));
                                                }
                                            }
                                            for identity in anonymous_dependencies {
                                                if anonymous_nominals.contains_key(
                                                    identity.with_canonical_producer().as_ref(),
                                                ) {
                                                    continue;
                                                }
                                                // A nominal the runtime caller is still
                                                // declaring has no facts to lend or ask
                                                // for; the call names it by identity
                                                // alone (RUE-2607).
                                                if call.declared_anonymous_nominals.iter().any(
                                                    |declared| {
                                                        declared.with_canonical_producer()
                                                            == identity.with_canonical_producer()
                                                    },
                                                ) {
                                                    continue;
                                                }
                                                // A nominal a body with no declaration
                                                // of its own produced (`let K = struct
                                                // { .. }` in an anonymous struct's
                                                // method, RUE-2590) is published by
                                                // that body's transaction.
                                                if let crate::StableProducerId::Function(function) =
                                                    &identity.producer
                                                    && function_definition_key(function).is_none()
                                                {
                                                    let produced = context.query_registered(
                                                        &$produced_anonymous_for_semantic_nucleus,
                                                        crate::body_query::BodyQueryKey::new(
                                                            (**function).clone(),
                                                            call.declaration.configuration.clone(),
                                                        ),
                                                    )?;
                                                    let rue_query::QueryOutcome::Success(produced) =
                                                        produced.outcome()
                                                    else {
                                                        unreachable!(
                                                            "BodyProducedAnonymous publishes typed values"
                                                        )
                                                    };
                                                    let fact = match produced {
                                                        crate::body_query::ProducedAnonymous::Produced(
                                                            produced,
                                                        ) => produced
                                                            .0
                                                            .iter()
                                                            .find(|nominal| {
                                                                nominal.identity.with_canonical_producer()
                                                                    == identity.with_canonical_producer()
                                                            })
                                                            .cloned()
                                                            .ok_or_else(|| {
                                                                Failure::Resolution(Arc::from(
                                                                    "anonymous nominal producer did not publish the requested identity",
                                                                ))
                                                            }),
                                                        crate::body_query::ProducedAnonymous::ProducerFailed(
                                                            failure,
                                                        ) => Err((**failure).clone()),
                                                    };
                                                    let merged = fact.and_then(|fact| {
                                                        crate::durable_semantics::merge_anonymous_nominal(
                                                            &mut anonymous_nominals,
                                                            &fact,
                                                        )
                                                        .map_err(|identity| {
                                                            Failure::Resolution(Arc::from(format!(
                                                                "conflicting durable anonymous facts for {identity:?}"
                                                            )))
                                                        })
                                                    });
                                                    if let Err(failure) = merged {
                                                        return Ok(QueryOutput::success(
                                                            Value::Failure(failure),
                                                        )
                                                        .with_terminal_kind(QueryTerminalKind::Failure));
                                                    }
                                                    continue;
                                                }
                                                let Some(dependency) = anonymous_nominal_query_key(
                                                    &identity,
                                                    &call.declaration.configuration,
                                                ) else {
                                                    return Ok(QueryOutput::success(Value::Failure(
                                                        Failure::Resolution(Arc::from(
                                                            "anonymous nominal argument has an unsupported producer",
                                                        )),
                                                    ))
                                                    .with_terminal_kind(QueryTerminalKind::Failure));
                                                };
                                                let dependency = context.query_registered(
                                                    family,
                                                    Key::AnonymousNominal(dependency),
                                                )?;
                                                let rue_query::QueryOutcome::Success(dependency) =
                                                    dependency.outcome()
                                                else {
                                                    unreachable!("SemanticNucleus publishes typed values")
                                                };
                                                match dependency {
                                                    Value::AnonymousNominal(value) => {
                                                        if let Err(identity) =
                                                            crate::durable_semantics::merge_anonymous_nominal(
                                                                &mut anonymous_nominals,
                                                                value,
                                                            )
                                                        {
                                                            return Ok(QueryOutput::success(
                                                                Value::Failure(Failure::Resolution(
                                                                    Arc::from(format!(
                                                                        "conflicting durable anonymous facts for {identity:?}"
                                                                    )),
                                                                )),
                                                            )
                                                            .with_terminal_kind(
                                                                QueryTerminalKind::Failure,
                                                            ));
                                                        }
                                                    }
                                                    Value::Failure(failure) => {
                                                        return Ok(QueryOutput::success(
                                                            Value::Failure(failure.clone()),
                                                        )
                                                        .with_terminal_kind(
                                                            QueryTerminalKind::Failure,
                                                        ));
                                                    }
                                                    _ => {
                                                        return Ok(QueryOutput::success(
                                                            Value::Failure(Failure::Resolution(
                                                                Arc::from(
                                                                    "anonymous nominal dependency returned the wrong projection",
                                                                ),
                                                            )),
                                                        )
                                                        .with_terminal_kind(
                                                            QueryTerminalKind::Failure,
                                                        ));
                                                    }
                                                }
                                            }
                                            let mut provider = SemanticNucleusTypeProvider {
                                                context,
                                                family,
                                                shells: &$shells_for_semantic_nucleus,
                                                names: &$names_for_semantic_nucleus,
                                                configuration: call
                                                    .declaration
                                                    .configuration
                                                    .clone(),
                                                substitutions: substitutions.clone(),
                                                value_substitutions: value_substitutions.clone(),
                                                deferred_value_parameters: BTreeMap::new(),
                                                deferred_value_read: false,
                                                anonymous_nominals,
                                                dependency_source: producer_key.clone(),
                                                dependency_kind: rue_air::DeclarationTypeDependencyKind::Body,
                                                dependencies: BTreeSet::new(),
                                                deferred_requirements: BTreeSet::new(),
                                                ownership_properties: BTreeMap::new(),
                                            };
                                            match resolve_deferred_value_parameter_types(
                                                &mut provider,
                                                &call.declaration.declaration.module,
                                                signature.callable_type_syntax.as_ref(),
                                                callable_parameters,
                                                &mut value_parameter_types,
                                            ) {
                                                Ok(()) => {}
                                                Err(ResolveSemanticSignatureError::Abort(abort)) => return Err(abort),
                                                Err(ResolveSemanticSignatureError::Failure(failure)) => {
                                                    return Ok(QueryOutput::success(Value::Failure(*failure))
                                                        .with_terminal_kind(QueryTerminalKind::Failure));
                                                }
                                            }
                                            // The root producer is also a
                                            // constructor-call boundary. Its
                                            // concrete type arguments must be
                                            // retained even when the body
                                            // itself has no ordinary call
                                            // site to observe them.
                                            for (index, parameter) in
                                                callable_parameters.iter().enumerate()
                                            {
                                                if parameter.bounds.is_empty()
                                                    || parameter.ty
                                                        != crate::durable_semantics::DurableType::ComptimeType
                                                {
                                                    continue;
                                                }
                                                let Some((_, argument)) = call
                                                    .type_arguments
                                                    .iter()
                                                    .find(|(name, _)| parameter.name.as_ref() == name.as_ref())
                                                else {
                                                    continue;
                                                };
                                                if !parameter.bounds.is_empty() {
                                                    provider.deferred_requirements.insert(
                                                        crate::semantic_query_nucleus::DeferredRequirement {
                                                            kind: crate::semantic_query_nucleus::DeferredRequirementKind::InterfaceBound {
                                                                callable: producer_key.clone(),
                                                                parameter_index: index as u32,
                                                            },
                                                            ty: argument.clone(),
                                                            source: Arc::new(crate::semantic_query_nucleus::DeferredRequirementSource {
                                                                declaration: call.declaration.declaration.clone(),
                                                                start: 0,
                                                                end: 0,
                                                            }),
                                                            application: None,
                                                        },
                                                    );
                                                }
                                            }
                                            // A bound the signature applied to
                                            // one of its own type parameters
                                            // (`comptime a: W(T, 2)` with
                                            // `comptime T: Equatable` on `W`)
                                            // was carried forward generic;
                                            // this call fixes `T`, so the
                                            // requirement holds of its
                                            // argument here (spec 6.8:15).
                                            for gate in signature.deferred_requirements.iter() {
                                                if !matches!(gate.kind, crate::semantic_query_nucleus::DeferredRequirementKind::InterfaceBound { .. })
                                                    || !SemanticNucleusTypeProvider::type_contains_unresolved_generic(&gate.ty)
                                                {
                                                    continue;
                                                }
                                                let mut gate = gate.clone();
                                                gate.ty = substitute_durable_generics(
                                                    &gate.ty,
                                                    &concrete_type_arguments,
                                                );
                                                provider.deferred_requirements.insert(gate);
                                            }
                                            let mut session = crate::durable_comptime::DurableComptimeSession::new(
                                                producer_key.clone(),
                                                call.declaration.declaration.clone(),
                                            )
                                            .expect("validated durable call session identity");
                                            session.set_root_bounds(
                                                crate::durable_comptime::EnclosingBounds::new(
                                                    callable_parameters,
                                                    &call.type_arguments,
                                                ),
                                            );
                                            let mut locals = BTreeMap::new();
                                            locals.extend(call.type_arguments.iter().map(
                                                |(name, value)| {
                                                    (
                                                        name.clone(),
                                                        EvaluatedSemanticConst::Value(
                                                            TypedSemanticConst::typed(
                                                                crate::durable_semantics::DurableConstValue::Type(value.clone()),
                                                                crate::durable_semantics::DurableType::ComptimeType,
                                                            ),
                                                        ),
                                                    )
                                                },
                                            ));
                                            locals.extend(call.value_arguments.iter().zip(value_parameter_types.iter()).map(
                                                |((name, value), ty)| {
                                                    (
                                                        name.clone(),
                                                        EvaluatedSemanticConst::Value(
                                                            TypedSemanticConst::typed(value.clone(), ty.clone()),
                                                        ),
                                                    )
                                                },
                                            ));
                                    let core = match crate::body_query::OwnedComptimeProgramCore::finalize_imports(
                                        core,
                                        || context.check_canceled(),
                                    ) {
                                        Ok(core) => core,
                                        Err(crate::body_query::ComptimeProgramProjectionFailure::Materialization(
                                            failure,
                                        )) => match semantic_materialization_failure(failure) {
                                            Ok(failure) => {
                                                return Ok(QueryOutput::success(
                                                    Value::Failure(failure),
                                                )
                                                .with_terminal_kind(QueryTerminalKind::Failure));
                                            }
                                            Err(abort) => return Err(abort),
                                        },
                                        Err(failure) => {
                                            return Ok(QueryOutput::success(Value::Failure(
                                                Failure::Resolution(Arc::from(format!(
                                                    "{failure:?}"
                                                ))),
                                            ))
                                            .with_terminal_kind(QueryTerminalKind::Failure));
                                        }
                                    };
                                            let (result, provider) = {
                                                let mut authority = DurableComptimeRootAuthority {
                                                    provider,
                                                    imports: $imports_for_semantic_nucleus.clone(),
                                                    session,
                                                    foreign: DurableComptimeForeignQueryAuthority {
                                                        context,
                                                        semantic_nucleus: family,
                                                        declaration_body_plan_artifacts:
                                                            &$artifacts_for_semantic_nucleus,
                                                        configuration: &call.declaration.configuration,
                                                    },
                                                    own_producer: producer.clone(),
                                                };
                                        authority
                                            .session
                                            .register_program(&core)
                                            .expect("callable program must register once");
                                                let root_identity = crate::durable_comptime::DurableComptimeIdentity::from(
                                                    producer,
                                                );
                                                let mut frame = rue_air::ComptimeFrame::callable_body(
                                                    program_key.clone(),
                                                    body,
                                                    root_identity.clone(),
                                                );
                                                frame.context = authority
                                                    .session
                                                    .file_for_program(&program_key)
                                                    .ok();
                                                frame.expected_result =
                                                    Some(expected_type.clone().into());
                                                let mut env = rue_air::ComptimeEnv::<
                                                    EvaluatedSemanticConst,
                                                    crate::durable_comptime::DurableComptimeType,
                                                    crate::durable_comptime::DurableComptimeName,
                                                    crate::durable_comptime::DurableComptimeFile,
                                                    crate::durable_comptime::DurableComptimeIdentity,
                                                >::new();
                                                env.type_subst = substitutions
                                                    .iter()
                                                    .map(|(name, ty)| {
                                                        (
                                                            crate::durable_comptime::DurableComptimeName::from(
                                                                name.clone(),
                                                            ),
                                                            crate::durable_comptime::DurableComptimeType(
                                                                ty.clone(),
                                                            ),
                                                        )
                                                    })
                                                    .collect();
                                                env.value_subst = value_substitutions
                                                    .iter()
                                                    .zip(value_parameter_types.iter())
                                                    .map(|((name, value), ty)| {
                                                        (
                                                            crate::durable_comptime::DurableComptimeName::from(
                                                                name.clone(),
                                                            ),
                                                            EvaluatedSemanticConst::Value(
                                                                TypedSemanticConst::typed(
                                                                    value.clone(),
                                                                    ty.clone(),
                                                                ),
                                                            ),
                                                        )
                                                    })
                                                    .collect();
                                                env.locals = locals
                                                    .into_iter()
                                                    .map(|(name, value)| {
                                                        (
                                                            crate::durable_comptime::DurableComptimeName::from(
                                                                name,
                                                            ),
                                                            value,
                                                        )
                                                    })
                                                    .collect();
                                                env.canonical_identity = Some(root_identity);
                                                let outcome = evaluate_durable_comptime_root(
                                                    &mut authority,
                                                    &call.declared_anonymous_nominals,
                                                    frame,
                                                    env,
                                                );
                                                let provider = authority.finish_root();
                                                let result = match durable_comptime_root_result(outcome) {
                                                    Ok(result) => result,
                                                    Err(failure) => return Ok(QueryOutput::failure(failure)),
                                                };
                                                (result, provider)
                                            };
                                            match result {
                                                Ok(EvaluatedSemanticConst::Value(value))
                                                    if matches!(value.value, crate::durable_semantics::DurableConstValue::Type(_)) =>
                                                {
                                                    let crate::durable_semantics::DurableConstValue::Type(ty) = &value.value else {
                                                        unreachable!()
                                                    };
                                                    Value::ComptimeCall(
                                                    crate::semantic_query_nucleus::ComptimeCallProjection {
                                                        result: crate::semantic_query_nucleus::ComptimeCallResultProjection::Type(ty.clone()),
                                                        anonymous_nominals: provider
                                                            .anonymous_nominals
                                                            .values()
                                                            .cloned()
                                                            .collect::<Vec<_>>()
                                                            .into(),
                                                        dependencies: provider
                                                            .dependencies
                                                            .iter()
                                                            .cloned()
                                                            .collect::<Vec<_>>()
                                                            .into(),
                                                        deferred_requirements: provider
                                                            .deferred_requirements
                                                            .iter()
                                                            .cloned()
                                                            .collect::<Vec<_>>()
                                                            .into(),
                                                    },
                                                )
                                                }
                                                // The projection drops the value's own type and every
                                                // consumer types it at the declared return type, so
                                                // check it here first, as a child call's frame is
                                                // checked when it finishes (RUE-2381).
                                                Ok(EvaluatedSemanticConst::Value(value)) => {
                                                    if let Some(failure) =
                                                        crate::durable_comptime::durable_call_result_mismatch(
                                                            &value,
                                                            &expected_type,
                                                        )
                                                    {
                                                        return Ok(QueryOutput::success(Value::Failure(failure))
                                                            .with_terminal_kind(QueryTerminalKind::Failure));
                                                    }
                                                    let value = Arc::unwrap_or_clone(value);
                                                    Value::ComptimeCall(
                                                        crate::semantic_query_nucleus::ComptimeCallProjection {
                                                            result: crate::semantic_query_nucleus::ComptimeCallResultProjection::Value(value.value),
                                                            anonymous_nominals: provider
                                                                .anonymous_nominals
                                                                .values()
                                                                .cloned()
                                                                .collect::<Vec<_>>()
                                                                .into(),
                                                            dependencies: provider
                                                                .dependencies
                                                                .iter()
                                                                .cloned()
                                                                .collect::<Vec<_>>()
                                                                .into(),
                                                            deferred_requirements: provider
                                                                .deferred_requirements
                                                                .iter()
                                                                .cloned()
                                                                .collect::<Vec<_>>()
                                                                .into(),
                                                        },
                                                    )
                                                }
                                                // A `-> type` function whose body is a module
                                                // expression (`@import("x.rue")`, `lib.sub`) reduces
                                                // to that module, as the same body bound by a `const`
                                                // does (spec 10.4:10, 4.14:28). The module travels as
                                                // the module type it names (RUE-2420).
                                                Ok(EvaluatedSemanticConst::Module(module)) => {
                                                    Value::ComptimeCall(
                                                        crate::semantic_query_nucleus::ComptimeCallProjection {
                                                            result: crate::semantic_query_nucleus::ComptimeCallResultProjection::Type(
                                                                crate::durable_semantics::DurableType::Module(module),
                                                            ),
                                                            anonymous_nominals: provider
                                                                .anonymous_nominals
                                                                .values()
                                                                .cloned()
                                                                .collect::<Vec<_>>()
                                                                .into(),
                                                            dependencies: provider
                                                                .dependencies
                                                                .iter()
                                                                .cloned()
                                                                .collect::<Vec<_>>()
                                                                .into(),
                                                            deferred_requirements: provider
                                                                .deferred_requirements
                                                                .iter()
                                                                .cloned()
                                                                .collect::<Vec<_>>()
                                                                .into(),
                                                        },
                                                    )
                                                }
                                                Ok(EvaluatedSemanticConst::TargetEnum(_)) => {
                                                    Value::Failure(Failure::Resolution(Arc::from(
                                                        "comptime function returned an unreduced target descriptor",
                                                    )))
                                                }
                                                Err(EvaluateSemanticConstError::Failure(failure)) => {
                                                    Value::Failure(*failure)
                                                }
                                                Err(EvaluateSemanticConstError::Abort(
                                                    QueryAbort::Cycle(nodes),
                                                )) => Value::Failure(Failure::Cycle(
                                                    semantic_nucleus_cycle_names(&nodes),
                                                )),
                                                Err(EvaluateSemanticConstError::Abort(abort)) => {
                                                    return Err(abort)
                                                }
                                            }
                                        }
                                    }
                                }
                    };
                    let kind = if matches!(value, Value::Failure(_)) {
                        QueryTerminalKind::Failure
                    } else {
                        QueryTerminalKind::Success
                    };
                    Ok(QueryOutput::success(value).with_terminal_kind(kind))
                },
            )
            .expect("the SemanticNucleus family has one canonical name")
    }};
}
