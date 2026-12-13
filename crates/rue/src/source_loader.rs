use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ahash::{AHashMap, AHashSet};
use rue_compiler::unstable::TestCandidateOutcome;
use rue_compiler::unstable::{
    AcceptedImportSource, CompilationCancellation, DiscoverySourceAssembler, ExplicitImportBinding,
    ImportDemandFrontier, ImportDemandMode, ImportDiscoveryPlan, ImportDiscoveryRequest,
    ImportDiscoveryWave, ImportInputRevision, ImportObservation, ImportObservationStatus,
    RootedParkOutcome, TrustedSuccessorDelta, abort_import_input_request,
    begin_import_input_request, begin_import_wave_with_accepted_reads,
    close_import_discovery_successor, close_import_input_request, closed_discovery_continuation,
    discovery_attempt, extend_import_wave, import_demand_frontier_for_roots,
    import_observation_ledger, plan_delta_roots, plan_round_roots,
    publish_import_observation_batch, publish_import_wave, publish_trusted_toolchain_successor,
    rooted_or_toolchain_park_with_cancellation, stage_import_discovery_successor,
    stage_import_input_request,
};
#[cfg(test)]
use rue_compiler::unstable::{
    MultiFileFormatter, SourceInfo, accepted_read_identity_lookups, accepted_read_identity_visits,
    committed_import_discovery, committed_successor_sharing, exact_import_groups_dispatched,
    handoff_observation_visits, handoff_observations, import_close_records_reduced,
    import_frontier_roots_requested, import_plan_groups_constructed,
    import_view_full_leaves_published, import_view_ledger_entries_cloned,
    import_view_overlay_leaves_published, import_view_read_entries_compared,
    import_view_source_entries_compared, parse_invalidation_entries_compared,
    parse_key_entries_compared, parse_modules_dispatched, parse_sources_materialized,
    snapshot_module_resolution_visits, snapshot_module_resolutions,
};
#[cfg(test)]
use rue_compiler::unstable::{frontend_query_invalidations, rooted_cfg};
use rue_compiler::unstable::{normalize_module_path, requested_path_for_module};
use rue_compiler::{
    AcceptedReadManifest, CompileErrors, CompileOptions, CompilerSession, CompilerSessionConfig,
    DependencyEnvelope, ExplicitModuleManifest, FileId, FileMetadataFingerprint,
    ImportDiscoveryContext, ImportDiscoveryStatus, ImportDiscoveryView, PhysicalFileIdentity,
    SourceMetadata, SourceSnapshot, TrustedToolchainModuleDemand, module_display_name,
    trusted_logical_path_for_requested,
};

use crate::host::HostPathContext;

/// The content fingerprint used by the long-lived filesystem observer.
///
/// Keeping the hash policy with the filesystem host means the producer's
/// accepted-read snapshot and the CLI watcher cannot silently diverge.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WatchFingerprint(u64);

impl WatchFingerprint {
    /// The fingerprint's raw value, for carrying it as plain data.
    pub fn value(self) -> u64 {
        self.0
    }

    /// A fingerprint from its raw value.
    pub fn from_value(value: u64) -> Self {
        Self(value)
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        Self(hash)
    }

    pub fn read(path: &Path) -> Option<Self> {
        if !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
            return None;
        }
        fs::read(path).ok().map(|bytes| Self::from_bytes(&bytes))
    }
}

/// One load-bearing filesystem observation and its expected fingerprint.
///
/// `requested_path` is retained separately from `canonical_path`: the watcher
/// must notice an import alias being deleted or retargeted even though the
/// canonical file may still exist. `None` records a candidate whose absence
/// selected a later resolution candidate, so its appearance is also a change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WatchInput {
    requested_path: PathBuf,
    canonical_path: PathBuf,
    expected_fingerprint: Option<WatchFingerprint>,
    symlink_boundary: Option<PathBuf>,
    expected_symlink_route: Arc<[PhysicalFileIdentity]>,
}

/// The plain-data form of a [`WatchInput`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WatchInputParts {
    pub requested_path: PathBuf,
    pub canonical_path: PathBuf,
    /// `None` records an expected absence.
    pub fingerprint: Option<u64>,
    pub symlink_boundary: Option<PathBuf>,
    /// `(volume, file)` identities along the expected symlink route.
    pub symlink_route: Vec<(u64, u64)>,
}

impl WatchInput {
    pub fn new(
        requested_path: PathBuf,
        canonical_path: PathBuf,
        fingerprint: WatchFingerprint,
    ) -> Self {
        Self {
            requested_path,
            canonical_path,
            expected_fingerprint: Some(fingerprint),
            symlink_boundary: None,
            expected_symlink_route: Arc::from([]),
        }
    }

    fn new_with_symlink_route(
        requested_path: PathBuf,
        canonical_path: PathBuf,
        fingerprint: WatchFingerprint,
        symlink_boundary: PathBuf,
        expected_symlink_route: Arc<[PhysicalFileIdentity]>,
    ) -> Self {
        Self {
            requested_path,
            canonical_path,
            expected_fingerprint: Some(fingerprint),
            symlink_boundary: Some(symlink_boundary),
            expected_symlink_route,
        }
    }

    /// Construct an input whose expected state is that the path does not
    /// exist. The watcher must retain this negative observation so creating
    /// the candidate invalidates the current compilation.
    pub fn expected_absence(path: PathBuf) -> Self {
        Self {
            canonical_path: path.clone(),
            requested_path: path,
            expected_fingerprint: None,
            symlink_boundary: None,
            expected_symlink_route: Arc::from([]),
        }
    }

    pub fn requested_path(&self) -> &Path {
        &self.requested_path
    }

    pub fn canonical_path(&self) -> &Path {
        &self.canonical_path
    }

    pub fn expected_fingerprint(&self) -> Option<WatchFingerprint> {
        self.expected_fingerprint
    }

    /// Reassemble an input from the parts [`Self::into_parts`] produced, so an
    /// observation can cross a process boundary and still be revalidated by
    /// the same publication guard (ADR-0085 §5).
    pub fn from_parts(parts: WatchInputParts) -> Self {
        Self {
            requested_path: parts.requested_path,
            canonical_path: parts.canonical_path,
            expected_fingerprint: parts.fingerprint.map(WatchFingerprint::from_value),
            symlink_boundary: parts.symlink_boundary,
            expected_symlink_route: parts
                .symlink_route
                .into_iter()
                .map(|(volume, file)| PhysicalFileIdentity::new(volume, file))
                .collect(),
        }
    }

    /// Every field of this observation as plain data.
    pub fn into_parts(self) -> WatchInputParts {
        WatchInputParts {
            requested_path: self.requested_path,
            canonical_path: self.canonical_path,
            fingerprint: self.expected_fingerprint.map(WatchFingerprint::value),
            symlink_boundary: self.symlink_boundary,
            symlink_route: self
                .expected_symlink_route
                .iter()
                .map(|identity| (identity.volume(), identity.file()))
                .collect(),
        }
    }

    fn symlink_route_changed(&self) -> bool {
        self.symlink_boundary.as_ref().is_some_and(|boundary| {
            symlink_route(&self.requested_path, boundary).as_ref()
                != self.expected_symlink_route.as_ref()
        })
    }
}

/// Report whether any accepted filesystem observation has changed.
///
/// Requested aliases, canonical targets, and expected-absence probes are all
/// part of the observation. Canonical fingerprints are read once for aliased
/// inputs so polling and publication share the same filesystem semantics.
pub fn watch_inputs_changed(inputs: &[WatchInput]) -> bool {
    watch_inputs_changed_with_reader(inputs, WatchFingerprint::read)
}

pub fn watch_inputs_changed_with_reader<F>(inputs: &[WatchInput], mut read: F) -> bool
where
    F: FnMut(&Path) -> Option<WatchFingerprint>,
{
    let mut canonical_fingerprints = AHashMap::new();
    inputs.iter().any(|input| {
        let requested = input.requested_path();
        let canonical = input.canonical_path();
        if input.symlink_route_changed() {
            return true;
        }
        if input.expected_fingerprint().is_none() {
            return !matches!(
                fs::canonicalize(requested),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            );
        }
        // Accepted source reads carry a captured canonical target even when
        // their original spellings matched. A formerly real directory can
        // have become a symlink since that capture. Other control inputs may
        // carry only an anchored spelling, without that source-read evidence.
        if (input.symlink_boundary.is_some() || requested != canonical)
            && fs::canonicalize(requested).ok().as_deref() != Some(canonical)
        {
            return true;
        }

        let observed = canonical_fingerprints
            .entry(canonical.to_owned())
            .or_insert_with(|| read(canonical));
        *observed != input.expected_fingerprint()
    })
}

pub fn watch_input_fingerprints(inputs: &[WatchInput]) -> Vec<Option<WatchFingerprint>> {
    let mut canonical_fingerprints = AHashMap::new();
    inputs
        .iter()
        .map(|input| {
            if input.symlink_route_changed() {
                return None;
            }
            if (input.symlink_boundary.is_some()
                || input.requested_path() != input.canonical_path())
                && fs::canonicalize(input.requested_path()).ok().as_deref()
                    != Some(input.canonical_path())
            {
                return None;
            }
            *canonical_fingerprints
                .entry(input.canonical_path().to_owned())
                .or_insert_with(|| WatchFingerprint::read(input.canonical_path()))
        })
        .collect()
}

/// One physical read an observation attempt made: where it read, and what it
/// found there — whether or not the read could be accepted as source.
///
/// The committed closure ([`ImportDiscoveryResult::watch_inputs`]) describes
/// the last attempt that *succeeded*. A failed attempt commits nothing, so a
/// module it read but never closed over is in no closure at all — and that
/// module is frequently the one the failure's diagnostic names and the one
/// being edited, because wiring a pre-existing broken file into the graph for
/// the first time is exactly how the failure arrives (RUE-2103).
///
/// A candidate the attempt could not read at all is recorded here too, under a
/// separate outcome. It has no accepted bytes, but it is the same workflow one
/// step earlier — the file is present and is being edited, it just is not
/// source yet (invalid UTF-8, a directory in the module's place). Recording
/// only accepted reads left that family with nothing for the debounce to
/// observe, so every save after the first was silent (RUE-2105).
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct AttemptedRead {
    requested_path: Arc<str>,
    outcome: AttemptedReadOutcome,
}

/// Owned wire-friendly projection of an attempted source read.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum AttemptedReadOutcomeParts {
    Accepted {
        canonical_path: String,
        content_fingerprint: u64,
    },
    Failed {
        reason: String,
        observed: u64,
        probe: bool,
        route_only: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct AttemptedReadParts {
    pub requested_path: String,
    pub outcome: AttemptedReadOutcomeParts,
}

impl AttemptedRead {
    pub fn into_parts(self) -> AttemptedReadParts {
        AttemptedReadParts {
            requested_path: self.requested_path.to_string(),
            outcome: match self.outcome {
                AttemptedReadOutcome::Accepted {
                    canonical_path,
                    content_fingerprint,
                } => AttemptedReadOutcomeParts::Accepted {
                    canonical_path: canonical_path.to_string(),
                    content_fingerprint,
                },
                AttemptedReadOutcome::Failed {
                    reason,
                    observed,
                    probe,
                    route_only,
                } => AttemptedReadOutcomeParts::Failed {
                    reason: reason.to_string(),
                    observed,
                    probe,
                    route_only,
                },
            },
        }
    }

    pub fn from_parts(parts: AttemptedReadParts) -> Self {
        Self {
            requested_path: Arc::from(parts.requested_path),
            outcome: match parts.outcome {
                AttemptedReadOutcomeParts::Accepted {
                    canonical_path,
                    content_fingerprint,
                } => AttemptedReadOutcome::Accepted {
                    canonical_path: Arc::from(canonical_path),
                    content_fingerprint,
                },
                AttemptedReadOutcomeParts::Failed {
                    reason,
                    observed,
                    probe,
                    route_only,
                } => AttemptedReadOutcome::Failed {
                    reason: Arc::from(reason),
                    observed,
                    probe,
                    route_only,
                },
            },
        }
    }

    /// Whether the loader-owned observation has changed. Tagged fingerprints
    /// are interpreted only here, beside their producer. Lexical denials
    /// never probe; canonical denials can observe routes without reading contents.
    pub fn changed(&self) -> bool {
        match &self.outcome {
            AttemptedReadOutcome::Accepted {
                canonical_path,
                content_fingerprint,
            } => {
                let requested = Path::new(self.requested_path.as_ref());
                let canonical = Path::new(canonical_path.as_ref());
                // An accepted source read is only safe to poll as a regular
                // file. In particular, do not hand a path replaced by a
                // FIFO/socket to fs::read: a watch retry must never block on
                // a route that the loader no longer accepts.
                if fs::canonicalize(requested).ok().as_deref() != Some(canonical)
                    || !fs::metadata(canonical).is_ok_and(|metadata| metadata.is_file())
                {
                    return true;
                }
                WatchFingerprint::read(canonical)
                    .is_none_or(|fingerprint| fingerprint.0 != *content_fingerprint)
            }
            AttemptedReadOutcome::Failed {
                observed,
                probe,
                route_only,
                ..
            } => {
                let path = Path::new(self.requested_path.as_ref());
                if *route_only {
                    return failed_route_fingerprint(path) != *observed;
                }
                *probe && failed_candidate_fingerprint(path) != *observed
            }
        }
    }
}

/// What an attempt found at an [`AttemptedRead`]'s path.
///
/// The two variants can never compare equal, so a path that failed to read is
/// always distinguishable from the same path read successfully — the record
/// keeps "I could not read this" and "I read exactly these bytes" apart even
/// when the fingerprints coincide.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum AttemptedReadOutcome {
    /// The attempt read this file and accepted its bytes as source. The
    /// fingerprint is the accepted bytes' content hash, not file metadata, so
    /// re-reading identical content compares equal: a rewrite that changes
    /// nothing is not a new revision, and only a real edit is.
    Accepted {
        canonical_path: Arc<str>,
        content_fingerprint: u64,
    },
    /// The attempt could not turn what is at this path into source. `reason`
    /// is the failure's shape, so a candidate that starts failing differently
    /// is a different record; `observed` is whatever the attempt could still
    /// see there, which is what makes one save distinguishable from the next.
    Failed {
        reason: Arc<str>,
        observed: u64,
        probe: bool,
        route_only: bool,
    },
}

/// Domain separators, so a raw-byte hash and a metadata hash for the same path
/// cannot coincide.
const FAILED_READ_CONTENT_TAG: u64 = 0x5255_4532_3130_3501;
const FAILED_READ_PLACE_TAG: u64 = 0x5255_4532_3130_3502;
const FAILED_READ_ROUTE_TAG: u64 = 0x5255_4532_3130_3503;

/// What an attempt can still observe about a candidate it failed to read.
///
/// A failed read has no accepted bytes to hash, so without this the record of
/// "I tried to read this and could not" is byte-for-byte identical on the next
/// 250ms retry and on the user's next save, and the watch debounce cannot tell
/// them apart (RUE-2105).
///
/// Metadata decides first, bytes second, on exactly the order the loader's own
/// routes use: a candidate is classified by `is_file()` and is never opened
/// unless it is a regular file. That order is load-bearing rather than tidy —
/// opening a named pipe for reading blocks until a writer appears, so a `mkfifo`
/// in a module's place would otherwise wedge the probe, and with it the watch
/// retry that called it, forever.
///
/// For a regular file the bytes are the fingerprint: the common shape is a file
/// that is present and perfectly readable but not *decodable* — invalid UTF-8 —
/// and hashing its bytes keeps the same content-not-metadata rule the accepted
/// half uses, so a rewrite that changes nothing still compares equal. Anything
/// else — a directory, a pipe, a socket, a device, a dangling symlink — and any
/// regular file whose bytes are unreachable anyway, such as a permission denial,
/// falls back to the identity and metadata of whatever *is* there, which is all
/// a failed attempt can see. Nothing at all hashes to zero.
///
/// Called only after a read has already failed, so it never runs on the
/// accepted path. The fallback deliberately never follows a symlink: the record
/// is about what is literally at the requested spelling.
fn failed_candidate_fingerprint(path: &Path) -> u64 {
    if fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
        && let Ok(bytes) = fs::read(path)
    {
        return WatchFingerprint::from_bytes(&bytes).0 ^ FAILED_READ_CONTENT_TAG;
    }
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return 0;
    };
    let identity = physical_file_identity(&metadata);
    let fingerprint = file_metadata_fingerprint(&metadata);
    let mut place = [0_u8; 40];
    for (slot, value) in place.chunks_exact_mut(8).zip([
        identity.volume(),
        identity.file(),
        fingerprint.length(),
        fingerprint.modified(),
        fingerprint.changed(),
    ]) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
    WatchFingerprint::from_bytes(&place).0 ^ FAILED_READ_PLACE_TAG
}

/// Fingerprint only the route facts needed to retry a canonically denied read.
/// It deliberately does not open the denied target's contents. Canonicalizing
/// the route and recording symlink targets makes a retarget from a denied
/// location to an allowed one observable without turning policy into a probe.
fn failed_route_fingerprint(path: &Path) -> u64 {
    let mut route = Vec::new();
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        if let Ok(target) = fs::read_link(&current) {
            route.extend_from_slice(current.as_os_str().as_encoded_bytes());
            route.push(0);
            route.extend_from_slice(target.as_os_str().as_encoded_bytes());
            route.push(0);
        }
    }
    if let Ok(canonical) = fs::canonicalize(path) {
        route.extend_from_slice(canonical.as_os_str().as_encoded_bytes());
    }
    WatchFingerprint::from_bytes(&route).0 ^ FAILED_READ_ROUTE_TAG
}

/// The reads one observation attempt made and could not accept.
///
/// Accepted reads survive a failed attempt in the assembler's manifest;
/// rejected ones survive nowhere, so the attempt collects them here as it goes
/// and its caller projects them alongside the manifest.
type FailedReads = Vec<AttemptedRead>;

/// Record a rejected observation, if it is one. Accepted and absent
/// observations are not failures: an accepted read is already in the
/// assembler's manifest, and an absent candidate is already a committed
/// `observed_absent_path`, which the watch closure covers.
fn record_failed_read(failed: &mut FailedReads, observation: &ImportObservation) {
    let requested = observation.request().requested_path();
    let (reason, probe, route_only): (String, bool, bool) = match observation.status() {
        ImportObservationStatus::Absent | ImportObservationStatus::PresentReadable { .. } => return,
        ImportObservationStatus::PresentUnreadable(reason) => {
            (format!("unreadable: {reason}"), true, false)
        }
        ImportObservationStatus::InvalidPhysicalType { canonical_path } => (
            format!("not a regular source file at '{canonical_path}'"),
            true,
            false,
        ),
        ImportObservationStatus::UnstableRead(reason) => {
            (format!("changed during its read: {reason}"), true, false)
        }
        // A lexically denied path must not be probed at all — declining the
        // filesystem is the whole content of that denial. A canonical denial
        // may observe only the route needed to notice a later retarget; the
        // manifest remains the authority on whether the target may be read.
        ImportObservationStatus::DeniedLexical => (
            "denied by the source manifest read policy".to_owned(),
            false,
            false,
        ),
        ImportObservationStatus::DeniedCanonical { canonical_path } => (
            format!("denied by the source manifest after resolving to '{canonical_path}'"),
            false,
            true,
        ),
        // An abandoned attempt is answered by its restart, never by this record.
        ImportObservationStatus::Cancelled => return,
    };
    push_failed_read(failed, requested, reason, probe, route_only);
}

/// Record a demanded trusted toolchain module the host could not acquire.
///
/// The same rule as [`record_failed_read`]: lexical denials never probe, and
/// canonical denials retain only route observations. Every
/// integrity failure is a statement about what is (or is not) under the
/// standard-library root, and observing it is what lets the next save be told
/// from the next retry.
fn record_failed_toolchain_demand(
    failed: &mut FailedReads,
    path: &Path,
    error: &ToolchainAcquisitionError,
) {
    let (reason, probe, route_only) = match error {
        ToolchainAcquisitionError::Hermetic(error) => (
            "denied by the source manifest read policy".to_owned(),
            false,
            error.route_only,
        ),
        // The failure's class, not its rendered text: the rendered diagnostic
        // is already the other half of the debounce key, and repeating it here
        // would add nothing this record does not already distinguish.
        ToolchainAcquisitionError::Toolchain(error) => (
            match error {
                ToolchainIntegrityError::StdRootUnavailable { .. } => {
                    "no standard-library root is configured".to_owned()
                }
                ToolchainIntegrityError::Missing { .. } => "missing from the toolchain".to_owned(),
                ToolchainIntegrityError::Unreadable { reason, .. } => {
                    format!("unreadable: {reason}")
                }
                ToolchainIntegrityError::Malformed { .. } => "malformed".to_owned(),
                ToolchainIntegrityError::UnsatisfiedAfterPublish { .. } => {
                    "unsatisfied after publication".to_owned()
                }
            },
            true,
            false,
        ),
    };
    push_failed_read(
        failed,
        path.to_string_lossy().as_ref(),
        reason,
        probe,
        route_only,
    );
}

fn push_failed_read(
    failed: &mut FailedReads,
    requested: &str,
    reason: String,
    probe: bool,
    route_only: bool,
) {
    failed.push(AttemptedRead {
        requested_path: Arc::from(requested),
        outcome: AttemptedReadOutcome::Failed {
            reason: Arc::from(reason),
            observed: if probe {
                failed_candidate_fingerprint(Path::new(requested))
            } else if route_only {
                failed_route_fingerprint(Path::new(requested))
            } else {
                0
            },
            probe,
            route_only,
        },
    });
}

/// Project an attempt's accepted-read manifest and its rejected reads into one
/// observation record.
///
/// Sorted and deduplicated over the whole record rather than ordered by the
/// manifest's module identity, so the record of two attempts over the same
/// files compares equal regardless of the order discovery happened to reach
/// them or how many times a round re-probed the same candidate.
fn attempted_reads_of(manifest: &AcceptedReadManifest, failed: &FailedReads) -> Vec<AttemptedRead> {
    let mut reads: Vec<AttemptedRead> = manifest
        .iter()
        .map(|entry| AttemptedRead {
            requested_path: Arc::from(entry.requested_path()),
            outcome: AttemptedReadOutcome::Accepted {
                canonical_path: Arc::from(entry.canonical_path()),
                content_fingerprint: entry.content_fingerprint(),
            },
        })
        .chain(failed.iter().cloned())
        .collect();
    reads.sort();
    reads.dedup();
    reads
}

#[derive(Debug)]
pub(crate) struct SourceManifest {
    path: PathBuf,
    display_path: String,
    working_directory: PathBuf,
    content_hash: WatchFingerprint,
    allowed: AHashSet<PathBuf>,
    declared_paths: AHashSet<PathBuf>,
}

impl SourceManifest {
    #[cfg(test)]
    pub(crate) fn load(path: &str) -> Result<Self, String> {
        let context = HostPathContext::capture()?;
        Self::load_with_context(path, &context)
    }

    pub(crate) fn load_with_context(path: &str, context: &HostPathContext) -> Result<Self, String> {
        let manifest_path = Path::new(path);
        let anchored_manifest_path = context.anchor(manifest_path);
        let resolved_manifest_path = normalize_lexical_path(&anchored_manifest_path);
        let content = fs::read_to_string(&anchored_manifest_path)
            .map_err(|e| format!("Error reading source manifest '{}': {}", path, e))?;
        let base_dir = resolved_manifest_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let base_dir = normalize_lexical_path(base_dir);

        let mut allowed = AHashSet::new();
        let mut declared_paths = AHashSet::new();
        for (line_index, raw_line) in content.lines().enumerate() {
            let line_number = line_index + 1;
            let entry = parse_source_manifest_entry(raw_line);
            if entry.is_empty() {
                continue;
            }

            let entry_path = Path::new(&entry);
            let resolved = if entry_path.is_absolute() {
                entry_path.to_path_buf()
            } else {
                base_dir.join(entry_path)
            };
            declared_paths.insert(normalize_lexical_path(&resolved));
            match fs::canonicalize(&resolved) {
                Ok(canonical) if canonical.is_file() => {
                    allowed.insert(canonical);
                }
                Ok(_) => {
                    return Err(format!(
                        "Error reading source manifest '{}': line {} entry '{}' is not a file",
                        path, line_number, entry
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    // A manifest grants an operation, not a claim that the
                    // candidate exists. Declared absent ambiguity arms must be
                    // observable without probing paths the policy did not name.
                }
                Err(error) => {
                    return Err(format!(
                        "Error reading source manifest '{}': line {} entry '{}' cannot be resolved: {}",
                        path, line_number, entry, error
                    ));
                }
            }
        }

        Ok(Self {
            path: anchored_manifest_path,
            display_path: path.to_owned(),
            working_directory: context.working_directory().to_owned(),
            content_hash: WatchFingerprint::from_bytes(content.as_bytes()),
            allowed,
            declared_paths,
        })
    }

    pub(crate) fn allows_canonical(&self, canonical: &Path) -> bool {
        self.allowed.contains(canonical)
    }

    pub(crate) fn declares_path_without_probe(&self, path: &Path) -> bool {
        self.declared_paths.contains(&normalize_lexical_path(path))
    }

    fn display_path(&self) -> String {
        self.display_path.clone()
    }

    fn reload(&self) -> Result<Self, String> {
        let context = HostPathContext::from_working_directory(self.working_directory.clone())
            .expect("a captured invocation directory is absolute");
        Self::load_with_context(&self.display_path, &context)
    }

    fn policy_revision(&self) -> String {
        let mut declared = self
            .declared_paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        declared.sort();
        let mut allowed = self
            .allowed
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        allowed.sort();
        format!(
            "manifest-v1\ndeclared={}\nallowed={}",
            declared.join("\0"),
            allowed.join("\0")
        )
    }

    /// Preserve the manifest read in a failed loader attempt without opening
    /// it a second time. A valid manifest normally becomes a committed
    /// `WatchInput`; on a later root-policy/discovery failure this projection
    /// keeps the same accepted input available to the watch backend.
    fn attempted_read(&self) -> AttemptedRead {
        AttemptedRead {
            requested_path: Arc::from(self.path.to_string_lossy().into_owned()),
            outcome: AttemptedReadOutcome::Accepted {
                canonical_path: Arc::from(self.path.to_string_lossy().into_owned()),
                content_fingerprint: self.content_hash.0,
            },
        }
    }
}

/// Reduce an already anchored path with the compiler's one path normalizer.
///
/// The driver anchors relative spellings at the captured invocation directory
/// or manifest base before calling this function. Every identity the compiler
/// mints is absolute. The reduction itself is not the driver's to
/// decide — a manifest key that collapsed `..` differently from the requested
/// path discovery mints would deny a file the compiler considers declared
/// (RUE-1979), so it delegates to `normalize_module_path`.
fn normalize_lexical_path(path: &Path) -> PathBuf {
    debug_assert!(
        path.is_absolute(),
        "path anchoring must happen at the invocation boundary"
    );
    PathBuf::from(normalize_module_path(&path.to_string_lossy()))
}

fn normalize_lexical_path_at(path: &Path, working_directory: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        working_directory.join(path)
    };
    PathBuf::from(normalize_module_path(&absolute.to_string_lossy()))
}

/// Capture the standard-library root in the same physical spelling every
/// candidate read canonicalizes to.
///
/// Discovery classifies a candidate as standard-library by comparing its
/// *canonical* path against this captured root, so the two must agree on how
/// the filesystem spells the location. A configured root frequently reaches the
/// compiler through a symlinked prefix: on macOS a `mktemp -d` root is spelled
/// `/var/folders/...` while canonicalization resolves it to
/// `/private/var/folders/...`. Normalizing that root only lexically rejected
/// every module in the bundle as escaping its own root (RUE-991).
///
/// A root that cannot be canonicalized keeps its lexical spelling. That case is
/// a missing or unreadable toolchain, which the trusted-acquisition
/// diagnostics report against the path the user configured.
fn capture_std_root(std_root: &Path) -> PathBuf {
    fs::canonicalize(std_root).unwrap_or_else(|_| normalize_lexical_path(std_root))
}

fn manifest_reference_module(
    wire: &str,
    captured: &BTreeMap<rue_compiler::ModuleId, AcceptedImportSource>,
) -> Result<rue_compiler::ModuleId, SourceLoadError> {
    let (is_standard, identity) = rue_compiler::unstable::decode_module_reference(wire)
        .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
    if !is_standard {
        ExplicitModuleManifest::module_id(&identity)
            .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))
            .and_then(|module| {
                if captured.contains_key(&module) {
                    Ok(module)
                } else {
                    Err(SourceLoadError::Message(format!(
                        "Error: manifest module {:?} was not captured",
                        identity
                    )))
                }
            })
    } else {
        let logical = format!(
            "{}{}",
            rue_compiler::TRUSTED_STANDARD_LIBRARY_NAMESPACE,
            identity
        );
        captured
            .keys()
            .find(|module| module.as_str() == logical)
            .cloned()
            .ok_or_else(|| {
                SourceLoadError::Message(format!(
                    "Error: standard-library module {:?} was not captured",
                    wire
                ))
            })
    }
}

#[derive(Debug)]
enum StableReadError {
    Io(std::io::Error),
    Changed,
}

struct StableRead {
    source: String,
    identity: PhysicalFileIdentity,
    fingerprint: FileMetadataFingerprint,
}

thread_local! {
    /// In-memory text that replaces files, by canonical path, for reads made
    /// on this thread while [`with_source_overrides`] runs. Empty in every
    /// ordinary load; a tool sets it to check an edit without writing it.
    static SOURCE_OVERRIDES: std::cell::RefCell<AHashMap<PathBuf, String>> =
        std::cell::RefCell::new(AHashMap::new());
    /// Canonical paths whose cached text must not be reused, so a load that
    /// follows an override re-reads them from disk.
    static FORCED_REREADS: std::cell::RefCell<AHashSet<PathBuf>> =
        std::cell::RefCell::new(AHashSet::new());
}

/// Run `load` with `overrides` replacing those files' text and with `rereads`
/// read afresh instead of from the retained ledger. Both are cleared when
/// `load` returns, including by unwinding.
pub(crate) fn with_source_overrides<T>(
    overrides: AHashMap<PathBuf, String>,
    rereads: AHashSet<PathBuf>,
    load: impl FnOnce() -> T,
) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            SOURCE_OVERRIDES.with(|overrides| overrides.borrow_mut().clear());
            FORCED_REREADS.with(|rereads| rereads.borrow_mut().clear());
        }
    }
    SOURCE_OVERRIDES.with(|cell| *cell.borrow_mut() = overrides);
    FORCED_REREADS.with(|cell| *cell.borrow_mut() = rereads);
    let _clear = Clear;
    load()
}

fn forced_reread(path: &Path) -> bool {
    FORCED_REREADS.with(|rereads| rereads.borrow().contains(path))
}

fn stable_read_to_string(path: &Path) -> Result<StableRead, StableReadError> {
    if let Some(source) = SOURCE_OVERRIDES.with(|overrides| overrides.borrow().get(path).cloned()) {
        let metadata = fs::metadata(path).map_err(StableReadError::Io)?;
        return Ok(StableRead {
            source,
            identity: physical_file_identity(&metadata),
            fingerprint: file_metadata_fingerprint(&metadata),
        });
    }
    let before = fs::metadata(path).map_err(StableReadError::Io)?;
    let mut file = fs::File::open(path).map_err(StableReadError::Io)?;
    let opened = file.metadata().map_err(StableReadError::Io)?;
    if !same_file_observation(&before, &opened) {
        return Err(StableReadError::Changed);
    }
    let mut source = String::new();
    file.read_to_string(&mut source)
        .map_err(StableReadError::Io)?;
    let after = file.metadata().map_err(StableReadError::Io)?;
    if !same_file_observation(&opened, &after) {
        return Err(StableReadError::Changed);
    }
    Ok(StableRead {
        source,
        identity: physical_file_identity(&opened),
        fingerprint: file_metadata_fingerprint(&opened),
    })
}

#[cfg(unix)]
fn physical_file_identity(metadata: &fs::Metadata) -> PhysicalFileIdentity {
    use std::os::unix::fs::MetadataExt;
    PhysicalFileIdentity::new(metadata.dev(), metadata.ino())
}

#[cfg(unix)]
fn file_metadata_fingerprint(metadata: &fs::Metadata) -> FileMetadataFingerprint {
    use std::os::unix::fs::MetadataExt;
    let modified = (metadata.mtime() as u64)
        .wrapping_mul(1_000_000_000)
        .wrapping_add(metadata.mtime_nsec() as u64);
    let changed = (metadata.ctime() as u64)
        .wrapping_mul(1_000_000_000)
        .wrapping_add(metadata.ctime_nsec() as u64);
    FileMetadataFingerprint::new(metadata.len(), modified, changed)
}

#[cfg(not(unix))]
fn physical_file_identity(_metadata: &fs::Metadata) -> PhysicalFileIdentity {
    PhysicalFileIdentity::new(0, 0)
}

#[cfg(not(unix))]
fn file_metadata_fingerprint(metadata: &fs::Metadata) -> FileMetadataFingerprint {
    use std::time::UNIX_EPOCH;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    FileMetadataFingerprint::new(metadata.len(), modified, 0)
}

#[cfg(unix)]
fn same_file_observation(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    left.dev() == right.dev()
        && left.ino() == right.ino()
        && left.len() == right.len()
        && left.mtime() == right.mtime()
        && left.mtime_nsec() == right.mtime_nsec()
        && left.ctime() == right.ctime()
        && left.ctime_nsec() == right.ctime_nsec()
}

#[cfg(not(unix))]
fn same_file_observation(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.len() == right.len()
        && left.modified().ok() == right.modified().ok()
        && left.is_file() == right.is_file()
}

// Cover the coarsest timestamp granularity still common on supported hosts
// (notably FAT's two-second modification times). Hashing is conservative; a
// shorter window can make two same-instant rewrites indistinguishable.
const FILESYSTEM_TIMESTAMP_WINDOW: Duration = Duration::from_secs(2);

fn metadata_requires_content_hash(
    previous_identity: PhysicalFileIdentity,
    previous_fingerprint: FileMetadataFingerprint,
    current: &fs::Metadata,
    now: SystemTime,
) -> bool {
    if physical_file_identity(current) != previous_identity
        || file_metadata_fingerprint(current) != previous_fingerprint
    {
        return true;
    }

    let Some(safe_before) = now.checked_sub(FILESYSTEM_TIMESTAMP_WINDOW) else {
        return true;
    };
    match current.modified() {
        Ok(modified) => modified >= safe_before,
        Err(_) => true,
    }
}

/// Capture the ordered physical identities of symlink components traversed
/// below a spelling's logical boundary. Ancestors shared by the host's path
/// layout (for example `/var -> /private/var`) are deliberately outside the
/// evidence: only project/std leaf or directory aliases are spelling-specific.
fn symlink_route(path: &Path, boundary: &Path) -> Arc<[PhysicalFileIdentity]> {
    let Ok(relative) = path.strip_prefix(boundary) else {
        return Arc::from([]);
    };
    let mut current = boundary.to_path_buf();
    let mut route = Vec::new();
    for component in relative.components() {
        current.push(component.as_os_str());
        let Ok(metadata) = fs::symlink_metadata(&current) else {
            continue;
        };
        if metadata.file_type().is_symlink()
            && let Some(identity) = symlink_component_identity(&metadata)
        {
            route.push(identity);
        }
    }
    route.into()
}

#[cfg(unix)]
fn symlink_component_identity(metadata: &fs::Metadata) -> Option<PhysicalFileIdentity> {
    use std::os::unix::fs::MetadataExt;

    Some(PhysicalFileIdentity::new(metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn symlink_component_identity(_: &fs::Metadata) -> Option<PhysicalFileIdentity> {
    None
}

fn accepted_source_from_read(
    entry: &rue_compiler::AcceptedReadManifestEntry,
    canonical_path: &Path,
    read: StableRead,
    cached_source: Option<Arc<String>>,
    boundary: &Path,
) -> Result<AcceptedImportSource, SourceLoadError> {
    let symlink_route = symlink_route(Path::new(entry.requested_path()), boundary);
    let observed = AcceptedImportSource::new(
        Arc::from(entry.requested_path()),
        Arc::from(canonical_path.to_string_lossy().into_owned()),
        read.identity,
        read.fingerprint,
        Arc::new(read.source),
    )
    .map(|source| source.with_symlink_route(symlink_route.clone()))
    .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
    let source = cached_source
        .filter(|_| observed.content_fingerprint() == entry.content_fingerprint())
        .unwrap_or_else(|| observed.source().clone());
    AcceptedImportSource::new(
        Arc::from(entry.requested_path()),
        Arc::from(canonical_path.to_string_lossy().into_owned()),
        read.identity,
        read.fingerprint,
        source,
    )
    .map(|source| source.with_symlink_route(symlink_route))
    .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))
}

fn reobserve_accepted_reads(
    snapshot: &SourceSnapshot,
    manifest: &AcceptedReadManifest,
    source_manifest: Option<&SourceManifest>,
    context: &ImportDiscoveryContext,
    control: DiscoveryControl<'_>,
    failed_reads: &mut FailedReads,
) -> Result<AHashMap<String, AcceptedImportSource>, SourceLoadError> {
    control.checkpoint()?;
    let now = SystemTime::now();
    let mut observed = AHashMap::with_capacity(manifest.len());
    for entry in manifest.iter() {
        control.checkpoint()?;
        test_reobserve_delay(control)?;
        let cached_source = snapshot
            .shared_source_for_module(entry.module())
            .ok_or_else(|| {
                SourceLoadError::Message(format!(
                    "Error: accepted read for {} has no cached source",
                    entry.module()
                ))
            })?;
        let requested_path = Path::new(entry.requested_path());
        let boundary = context.boundary_for_requested(requested_path);
        if source_manifest.is_some_and(|policy| !policy.declares_path_without_probe(requested_path))
        {
            push_failed_read(
                failed_reads,
                entry.requested_path(),
                "denied by the source manifest read policy".to_owned(),
                false,
                false,
            );
            continue;
        }
        // The requested spelling is the watchable authority. Re-resolve it on
        // every retained observation so replacing an imported/root symlink
        // cannot keep feeding the old canonical file into the next graph.
        let canonical_path = match fs::canonicalize(requested_path) {
            Ok(path) => path,
            Err(error) => {
                push_failed_read(
                    failed_reads,
                    entry.requested_path(),
                    format!("unreadable: {error}"),
                    true,
                    false,
                );
                continue;
            }
        };
        if source_manifest.is_some_and(|policy| !policy.allows_canonical(&canonical_path)) {
            push_failed_read(
                failed_reads,
                entry.requested_path(),
                "denied by the source manifest after canonicalization".to_owned(),
                false,
                true,
            );
            continue;
        }
        if !canonical_path.is_file() {
            push_failed_read(
                failed_reads,
                entry.requested_path(),
                "not a regular source file".to_owned(),
                true,
                false,
            );
            continue;
        }
        let canonical_unchanged = canonical_path == Path::new(entry.canonical_path());
        let metadata = match fs::metadata(&canonical_path) {
            Ok(metadata) => metadata,
            Err(error) => {
                push_failed_read(
                    failed_reads,
                    entry.requested_path(),
                    format!("unreadable: {error}"),
                    true,
                    false,
                );
                continue;
            }
        };
        let accepted = if canonical_unchanged
            && !forced_reread(&canonical_path)
            && !metadata_requires_content_hash(
                entry.metadata_identity(),
                entry.metadata_fingerprint(),
                &metadata,
                now,
            ) {
            AcceptedImportSource::new(
                Arc::from(entry.requested_path()),
                Arc::from(canonical_path.to_string_lossy().into_owned()),
                entry.metadata_identity(),
                entry.metadata_fingerprint(),
                cached_source,
            )
            .map(|source| source.with_symlink_route(symlink_route(requested_path, boundary)))
            .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?
        } else {
            let read = match stable_read_to_string(&canonical_path) {
                Ok(read) => read,
                Err(error) => {
                    let reason = match error {
                        StableReadError::Io(error) => format!("unreadable: {error}"),
                        StableReadError::Changed => {
                            "changed during its read: candidate metadata changed during read"
                                .to_owned()
                        }
                    };
                    push_failed_read(failed_reads, entry.requested_path(), reason, true, false);
                    continue;
                }
            };
            accepted_source_from_read(
                entry,
                &canonical_path,
                read,
                canonical_unchanged.then_some(cached_source.clone()),
                boundary,
            )?
        };
        control.checkpoint()?;
        observed.insert(entry.requested_path().to_owned(), accepted);
    }
    control.checkpoint()?;
    Ok(observed)
}

fn execute_import_request(
    request: ImportDiscoveryRequest,
    source_manifest: Option<&SourceManifest>,
    reobserved_reads: Option<&AHashMap<String, AcceptedImportSource>>,
    failed_reads: &mut FailedReads,
    control: DiscoveryControl<'_>,
) -> Result<ImportObservation, SourceLoadError> {
    control.checkpoint()?;
    let observation =
        execute_import_request_uncancelled(request, source_manifest, reobserved_reads);
    // Every filesystem answer this host gives a discovery frontier passes
    // through here, so this is the one place a rejected read can be recorded
    // for all of them: policy denial, a missing canonical route, a directory
    // where a file belongs, an I/O error, undecodable bytes, or a route that
    // moved mid-read (RUE-2105).
    record_failed_read(failed_reads, &observation);
    control.checkpoint()?;
    Ok(observation)
}

/// Host-side captures for an explicit manifest request. The serialized
/// bindings select a source by logical identity; this map contains only bytes
/// and provenance freshly read under the current host authority.
struct ExplicitManifestInput {
    bindings: BTreeMap<(String, String), Option<rue_compiler::ModuleId>>,
}

impl ExplicitManifestInput {
    fn validate_plan(&self, plan: &ImportDiscoveryPlan) -> Result<(), SourceLoadError> {
        let actual = plan
            .groups()
            .iter()
            .filter_map(|group| group.first())
            .map(|request| {
                (
                    request.occurrence().importer().as_str().to_owned(),
                    request.exact_specifier().to_owned(),
                )
            })
            .collect::<std::collections::BTreeSet<_>>();
        let declared = self
            .bindings
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        if actual != declared {
            return Err(SourceLoadError::Message(
                "Error: explicit module manifest import bindings do not exactly cover the parsed source closure"
                    .into(),
            ));
        }
        Ok(())
    }
}

fn execute_import_request_uncancelled(
    request: ImportDiscoveryRequest,
    source_manifest: Option<&SourceManifest>,
    reobserved_reads: Option<&AHashMap<String, AcceptedImportSource>>,
) -> ImportObservation {
    if let Some(source) = reobserved_reads
        .and_then(|reads| reads.get(request.requested_path()))
        .cloned()
    {
        return ImportObservation::accepted(request, source)
            .expect("re-observed source matches its compiler request");
    }
    let candidate = Path::new(request.requested_path());
    if source_manifest.is_some_and(|manifest| !manifest.declares_path_without_probe(candidate)) {
        return ImportObservation::failure(request, ImportObservationStatus::DeniedLexical)
            .expect("lexical denial is a valid terminal observation");
    }

    match fs::canonicalize(candidate) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            ImportObservation::absent(request)
        }
        Err(error) => ImportObservation::failure(
            request,
            ImportObservationStatus::PresentUnreadable(Arc::from(error.to_string())),
        )
        .expect("unreadable candidates are valid terminal observations"),
        Ok(canonical)
            if source_manifest.is_some_and(|manifest| !manifest.allows_canonical(&canonical)) =>
        {
            ImportObservation::failure(
                request,
                ImportObservationStatus::DeniedCanonical {
                    canonical_path: Arc::from(canonical.to_string_lossy().into_owned()),
                },
            )
            .expect("canonical denial is a valid terminal observation")
        }
        Ok(canonical) if !canonical.is_file() => ImportObservation::failure(
            request,
            ImportObservationStatus::InvalidPhysicalType {
                canonical_path: Arc::from(canonical.to_string_lossy().into_owned()),
            },
        )
        .expect("non-file candidates are valid terminal observations"),
        Ok(canonical) => match stable_read_to_string(&canonical) {
            Ok(read) => {
                let accepted = AcceptedImportSource::new(
                    Arc::from(request.requested_path()),
                    Arc::from(canonical.to_string_lossy().into_owned()),
                    read.identity,
                    read.fingerprint,
                    Arc::new(read.source),
                )
                .map(|source| {
                    source.with_symlink_route(symlink_route(
                        candidate,
                        request.context().boundary_for_requested(candidate),
                    ))
                })
                .expect("stable file reads satisfy accepted import invariants");
                ImportObservation::accepted(request, accepted)
                    .expect("accepted source matches its compiler request")
            }
            Err(StableReadError::Io(error)) => ImportObservation::failure(
                request,
                ImportObservationStatus::PresentUnreadable(Arc::from(error.to_string())),
            )
            .expect("read failures are valid terminal observations"),
            Err(StableReadError::Changed) => ImportObservation::failure(
                request,
                ImportObservationStatus::UnstableRead(Arc::from(
                    "candidate metadata changed during read",
                )),
            )
            .expect("unstable reads are valid terminal observations"),
        },
    }
}

pub(crate) fn parse_source_manifest_entry(raw_line: &str) -> String {
    let mut entry = String::new();
    let mut escaped = false;

    for ch in raw_line.chars() {
        if escaped {
            if ch == '#' {
                entry.push('#');
            } else {
                entry.push('\\');
                entry.push(ch);
            }
            escaped = false;
            continue;
        }

        match ch {
            '\\' => escaped = true,
            '#' => break,
            _ => entry.push(ch),
        }
    }

    if escaped {
        entry.push('\\');
    }

    entry.trim().to_string()
}

fn validate_manifest_allows_source_with_display(
    manifest: Option<&SourceManifest>,
    source_path: &str,
    display_path: &str,
    role: &str,
) -> Result<(), String> {
    let Some(manifest) = manifest else {
        return Ok(());
    };

    let Ok(canonical) = fs::canonicalize(source_path) else {
        // The normal source read path will produce the precise filesystem error.
        return Ok(());
    };

    if manifest.allows_canonical(&canonical) {
        return Ok(());
    }

    Err(format!(
        "Error: {role} source '{}' is not listed in source manifest '{}'\nManifest entries are allowed source reads, not extra semantic roots.",
        display_path,
        manifest.display_path()
    ))
}

pub(crate) struct SourceLoadRequest<'a> {
    pub(crate) root_source: &'a str,
    pub(crate) source_manifest_path: Option<&'a str>,
    pub(crate) std_root: Option<&'a Path>,
    pub(crate) compiler_config: CompilerSessionConfig,
    pub(crate) path_context: &'a HostPathContext,
}

#[derive(Debug)]
pub enum SourceLoadError {
    Message(String),
    Compiler {
        snapshot: Option<SourceSnapshot>,
        errors: CompileErrors,
    },
    /// A trusted toolchain module a reached fallible intrinsic requires could
    /// not be acquired because the toolchain itself is broken (missing,
    /// unreadable, or malformed std). This is a broken-installation /
    /// environmental error, not a program error — surfaced loudly with its own
    /// message.
    Toolchain(ToolchainIntegrityError),
    /// A caller-supplied supersession probe reported a newer source revision
    /// while import discovery was re-closing the graph (RUE-1830). Before the
    /// atomic close boundary the attempt is aborted and the prior committed
    /// selection remains authoritative. A change observed just after that
    /// boundary reports supersession while retaining the coherent new close.
    Superseded,
    /// A trusted toolchain module resolves to a path the hermetic build
    /// configuration forbids (RUE-1112). This is deterministically DISTINCT
    /// from a broken toolchain: the installation may be intact, but the sandbox
    /// policy denies the read, so the remedy is the source manifest, not the
    /// toolchain. It carries its own outer classification and presentation, never
    /// the "toolchain integrity" / broken-installation framing.
    HermeticDenial(HermeticDenialError),
}

/// A failed initial load together with the loader's own read ledger. The
/// ledger is captured while discovery is running; consumers must not infer it
/// later from rendered diagnostics or probe paths outside the loader policy.
#[derive(Debug)]
pub struct SourceLoadFailure {
    pub error: SourceLoadError,
    pub attempted_reads: Vec<AttemptedRead>,
}

impl From<SourceLoadError> for SourceLoadFailure {
    fn from(error: SourceLoadError) -> Self {
        Self {
            error,
            attempted_reads: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct DiscoveryControl<'a> {
    supersession: Option<&'a dyn Fn() -> bool>,
    /// The admitted request's cancellation, when the caller has one. Every
    /// checkpoint observes it beside the supersession probe, and the semantic
    /// probe inside toolchain acquisition runs under its token, so a canceled
    /// request stops inside a long body-closure analysis rather than only
    /// between acquisition rounds (RUE-2174).
    cancellation: Option<&'a CompilationCancellation>,
}

impl<'a> DiscoveryControl<'a> {
    fn superseding(supersession: Option<&'a dyn Fn() -> bool>) -> Self {
        Self {
            supersession,
            cancellation: None,
        }
    }

    fn cancellable(cancellation: &'a CompilationCancellation) -> Self {
        Self {
            supersession: None,
            cancellation: Some(cancellation),
        }
    }

    fn checkpoint(self) -> Result<(), SourceLoadError> {
        if self
            .cancellation
            .is_some_and(CompilationCancellation::is_canceled)
        {
            return Err(SourceLoadError::Superseded);
        }
        check_supersession(self.supersession)
    }

    /// The token the semantic probe runs under: the request's own when the
    /// caller supplied one, otherwise one nobody can cancel, which is exactly
    /// the one-shot driver's uncancellable probe.
    fn probe_cancellation(self) -> CompilationCancellation {
        self.cancellation.cloned().unwrap_or_default()
    }
}

// Production-inert watch synchronization. The CLI integration harness uses
// this only to hold a retained re-observation inside its first filesystem
// boundary long enough to place an edit there deterministically. Unlike a
// fixed sleep, the wait polls the real cycle supersession authority and exits
// as soon as the change monitor observes newer bytes.
const TEST_REOBSERVE_DELAY_ENV: &str = "RUE_WATCH_TEST_REOBSERVE_DELAY_MS";
const TEST_WATCH_PROTOCOL_ENV: &str = "RUE_WATCH_TEST_PROTOCOL";
static TEST_REOBSERVE_DELAY_USED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn test_reobserve_delay(control: DiscoveryControl<'_>) -> Result<(), SourceLoadError> {
    if control.supersession.is_none() {
        return Ok(());
    }
    if env::var_os(TEST_WATCH_PROTOCOL_ENV).is_none() {
        return Ok(());
    }
    let Ok(delay) = env::var(TEST_REOBSERVE_DELAY_ENV) else {
        return Ok(());
    };
    let Ok(milliseconds) = delay.parse::<u64>() else {
        return Ok(());
    };
    if TEST_REOBSERVE_DELAY_USED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return Ok(());
    }
    if let Some(path) = env::var_os(TEST_WATCH_PROTOCOL_ENV)
        && let Ok(mut protocol) = fs::OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = writeln!(protocol, "reobserve-read-boundary");
        let _ = protocol.flush();
    }
    let deadline = Instant::now() + Duration::from_millis(milliseconds.min(5_000));
    while Instant::now() < deadline {
        control.checkpoint()?;
        std::thread::sleep(Duration::from_millis(5));
    }
    control.checkpoint()
}

/// Report a compiler-owned input failure raised while the driver was capturing
/// its discovery context.
///
/// The reachable case is the project-root/standard-library-root overlap policy
/// `ImportDiscoveryContext::new` owns (RUE-1979). It is a typed compiler input
/// error rather than a driver message, so one code and one rendering answer for
/// it whether the context is captured by this driver or by an embedder.
pub(crate) fn source_load_compiler_error(error: rue_error::CompileError) -> SourceLoadError {
    SourceLoadError::Compiler {
        snapshot: None,
        errors: CompileErrors::from(error),
    }
}

/// Turn a host-side contradiction into the canonical graceful ICE diagnostic.
/// These failures are not environmental source-load/toolchain errors: they
/// mean the compiler's own continuation protocol violated its invariant.
pub(crate) fn source_load_internal_error(
    snapshot: Option<SourceSnapshot>,
    message: impl Into<String>,
) -> SourceLoadError {
    SourceLoadError::Compiler {
        snapshot,
        errors: CompileErrors::from(rue_error::ice_error!(message.into())),
    }
}

fn prepare_source_load_errors(errors: CompileErrors) -> CompileErrors {
    with_import_migration_helps(&errors)
}

fn prepare_source_load_error(error: SourceLoadError) -> SourceLoadError {
    match error {
        SourceLoadError::Compiler { snapshot, errors } => SourceLoadError::Compiler {
            snapshot,
            errors: prepare_source_load_errors(errors),
        },
        error => error,
    }
}

/// Add presentation-only migration help to module-not-found diagnostics.
///
/// This belongs to the driver library because source-load failures can cross
/// the host boundary before the command-line renderer exists. All diagnostic
/// batches for one request use the same sibling probe cache, so text and JSON
/// renderings observe one frozen filesystem fact set.
pub fn with_import_migration_helps(errors: &CompileErrors) -> CompileErrors {
    with_import_migration_helps_batches(&[errors])
        .pop()
        .expect("one diagnostic batch produces one result")
}

pub fn with_import_migration_helps_batches(batches: &[&CompileErrors]) -> Vec<CompileErrors> {
    let mut sibling_exists = AHashMap::<String, bool>::new();
    batches
        .iter()
        .map(|errors| {
            let mut enriched = CompileErrors::new();
            for error in errors.iter() {
                let sibling = match &error.kind {
                    rue_error::ErrorKind::ModuleNotFound { path, candidates }
                        if !path.ends_with(".rue") =>
                    {
                        let basename = Path::new(path)
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or(path);
                        let facade_suffix = format!("/_{basename}.rue");
                        candidates.iter().find_map(|candidate: &String| {
                            let sibling =
                                format!("{}.rue", candidate.strip_suffix(&facade_suffix)?);
                            let exists = *sibling_exists
                                .entry(sibling.clone())
                                .or_insert_with(|| Path::new(&sibling).is_file());
                            exists.then_some((path.clone(), sibling))
                        })
                    }
                    _ => None,
                };
                match sibling {
                    Some((path, sibling)) => enriched.push(error.clone().with_help(format!(
                        "an extensionless import names the directory facade; the file module \
                 '{sibling}' is imported with its extension: @import(\"{path}.rue\")"
                    ))),
                    None => enriched.push(error.clone()),
                }
            }
            enriched
        })
        .collect()
}

pub(crate) fn load(
    request: SourceLoadRequest<'_>,
) -> Result<ImportDiscoveryResult, SourceLoadError> {
    load_with_observations(request).map_err(|failure| failure.error)
}

/// Load a fresh root while retaining the canonical loader read ledger when
/// discovery rejects it. This is the only initial-failure observation source;
/// callers must not reconstruct it from diagnostics after the fact.
pub(crate) fn load_with_observations(
    request: SourceLoadRequest<'_>,
) -> Result<ImportDiscoveryResult, SourceLoadFailure> {
    // Source loading is the first half of the `compile` root: manifest policy,
    // then the demand-driven import-discovery frontier. It was previously
    // timed only through the `parse_file` spans it happens to contain, which
    // left the rest of discovery in the root's unattributed residual (RUE-786).
    let _span =
        tracing::info_span!("source_loading", phase = "source_discovery_and_parsing").entered();
    let manifest = {
        let _span = tracing::info_span!("source_manifest").entered();
        let manifest = match request.source_manifest_path {
            Some(path) => match SourceManifest::load_with_context(path, request.path_context) {
                Ok(manifest) => Some(manifest),
                Err(error) => {
                    let requested = request.path_context.anchor(Path::new(path));
                    let mut attempted_reads = FailedReads::new();
                    // The manifest path is an explicit request input, so its
                    // own failure may be probed to wake a repair. The loader
                    // owns this observation; consumers must not rediscover it
                    // by parsing the rendered diagnostic.
                    push_failed_read(
                        &mut attempted_reads,
                        requested.to_string_lossy().as_ref(),
                        error.clone(),
                        true,
                        false,
                    );
                    return Err(SourceLoadFailure {
                        error: SourceLoadError::Message(error),
                        attempted_reads,
                    });
                }
            },
            None => None,
        };
        let root_path = normalize_lexical_path_at(
            Path::new(request.root_source),
            request.path_context.working_directory(),
        );
        if let Err(error) = validate_manifest_allows_source_with_display(
            manifest.as_ref(),
            &root_path.to_string_lossy(),
            request.root_source,
            "root",
        ) {
            return Err(SourceLoadFailure {
                error: SourceLoadError::Message(error),
                attempted_reads: manifest
                    .as_ref()
                    .map(|manifest| vec![manifest.attempted_read()])
                    .unwrap_or_default(),
            });
        }
        manifest
    };
    let manifest_attempt = manifest.as_ref().map(SourceManifest::attempted_read);
    let std_root = request
        .std_root
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| request.path_context.anchor(path));
    discover_and_load_imports_with_configuration_with_observations(
        request.root_source,
        manifest,
        std_root.as_deref(),
        request.compiler_config,
        request.path_context,
    )
    .map_err(|mut failure| {
        if let Some(manifest_attempt) = manifest_attempt {
            failure.attempted_reads.push(manifest_attempt);
            failure.attempted_reads.sort();
            failure.attempted_reads.dedup();
        }
        failure.error = prepare_source_load_error(failure.error);
        failure
    })
}

/// Load a build-system supplied closed module set. Every declared path is read
/// exactly once under the captured host boundary, then the existing compiler
/// discovery query is driven with exact `(importer, literal)` bindings. The
/// compiler therefore still owns import recognition and closure; this mode
/// only replaces filesystem candidate observation with validated manifest
/// observations.
/// A captured explicit closure kept separate from the session it was staged
/// into. Retained hosts install this only after the canonical close succeeds.
pub(crate) struct ExplicitManifestCandidate {
    source_snapshot: SourceSnapshot,
    resolution: SourceResolutionInputs,
    read_manifest: AcceptedReadManifest,
    observed_absent_paths: Vec<PathBuf>,
    attempted_reads: Vec<AttemptedRead>,
    revision: Arc<ImportDiscoveryView>,
    #[cfg(test)]
    input_revision: ImportInputRevision,
    #[cfg(test)]
    witness_discharge: WitnessDischarge,
    assembler: DiscoverySourceAssembler,
    std_root: Option<PathBuf>,
    source_manifest: Option<SourceManifest>,
    explicit_manifest_path: Option<PathBuf>,
    explicit_manifest_fingerprint: Option<WatchFingerprint>,
    explicit_manifest_std_root: Option<PathBuf>,
    explicit_source_manifest_path: Option<PathBuf>,
    witness: ImportDemandFrontier,
}

pub(crate) fn load_explicit_manifest(
    request: SourceLoadRequest<'_>,
    manifest_path: &str,
    manifest_std_root: Option<&Path>,
) -> Result<ImportDiscoveryResult, SourceLoadError> {
    let _span = tracing::info_span!(
        "source_loading",
        phase = "source_discovery_and_parsing",
        origin = "explicit_module_manifest"
    )
    .entered();
    let mut session = CompilerSession::with_configuration(request.compiler_config.clone());
    let candidate = load_explicit_manifest_candidate_inner(
        request,
        manifest_path,
        manifest_std_root,
        &mut session,
        None,
    )?;
    Ok(ImportDiscoveryResult::from_explicit_candidate(
        candidate, session,
    ))
}

pub(crate) fn load_explicit_manifest_candidate(
    request: SourceLoadRequest<'_>,
    manifest_path: &str,
    manifest_std_root: Option<&Path>,
    staging: &mut CompilerSession,
    supersession: Option<&dyn Fn() -> bool>,
) -> Result<ExplicitManifestCandidate, SourceLoadError> {
    let _span = tracing::info_span!(
        "source_loading",
        phase = "source_discovery_and_parsing",
        origin = "explicit_module_manifest"
    )
    .entered();
    load_explicit_manifest_candidate_inner(
        request,
        manifest_path,
        manifest_std_root,
        staging,
        supersession,
    )
}

fn load_explicit_manifest_candidate_inner(
    request: SourceLoadRequest<'_>,
    manifest_path: &str,
    manifest_std_root: Option<&Path>,
    staging: &mut CompilerSession,
    supersession: Option<&dyn Fn() -> bool>,
) -> Result<ExplicitManifestCandidate, SourceLoadError> {
    check_supersession(supersession)?;
    let manifest_path = request.path_context.anchor(Path::new(manifest_path));
    let bytes = fs::read(&manifest_path).map_err(|error| {
        SourceLoadError::Message(format!(
            "Error reading module manifest '{}': {error}",
            manifest_path.display()
        ))
    })?;
    let manifest = ExplicitModuleManifest::parse(&bytes)
        .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
    check_supersession(supersession)?;
    let manifest_fingerprint = WatchFingerprint::from_bytes(&bytes);
    let root_path = normalize_lexical_path_at(
        Path::new(request.root_source),
        request.path_context.working_directory(),
    );
    let source_manifest = request
        .source_manifest_path
        .map(|path| SourceManifest::load_with_context(path, request.path_context))
        .transpose()
        .map_err(SourceLoadError::Message)?;
    if source_manifest
        .as_ref()
        .is_some_and(|manifest| !manifest.declares_path_without_probe(&root_path))
    {
        return Err(SourceLoadError::Message(
            "Error: root source is not declared by the source manifest".into(),
        ));
    }
    let root_dir = root_path
        .parent()
        .unwrap_or_else(|| Path::new("/"))
        .to_path_buf();
    // Declared paths use the same captured project root as the compiler's
    // logical identities. This keeps generated manifests relocatable within a
    // build invocation even when the manifest file itself lives elsewhere.
    let manifest_base = root_dir.clone();
    let configured_std_root = manifest_std_root
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| request.path_context.anchor(path));
    let std_root = configured_std_root.as_deref().map(capture_std_root);
    let root_canonical = fs::canonicalize(&root_path).map_err(|error| {
        SourceLoadError::Message(format!("Error reading {}: {error}", root_path.display()))
    })?;
    if source_manifest
        .as_ref()
        .is_some_and(|manifest| !manifest.allows_canonical(&root_canonical))
    {
        return Err(SourceLoadError::Message(
            "Error: root source escapes the source manifest after canonicalization".into(),
        ));
    }
    let canonical_root_dir = root_canonical
        .parent()
        .map(|path| path.to_string_lossy().into_owned());
    let context = ImportDiscoveryContext::new(
        1,
        root_dir.to_string_lossy(),
        canonical_root_dir.as_deref(),
        std_root
            .as_deref()
            .map(|path| path.to_string_lossy())
            .as_deref(),
        source_manifest
            .as_ref()
            .map(SourceManifest::policy_revision)
            .unwrap_or_else(|| "explicit-module-manifest-v1".into()),
    )
    .map_err(source_load_compiler_error)?;
    let root_read = stable_read_to_string(&root_canonical).map_err(|error| {
        SourceLoadError::Message(format!("Error reading {}: {error:?}", root_path.display()))
    })?;
    check_supersession(supersession)?;
    let root_accepted = AcceptedImportSource::new(
        Arc::from(root_path.to_string_lossy().into_owned()),
        Arc::from(root_canonical.to_string_lossy().into_owned()),
        root_read.identity,
        root_read.fingerprint,
        Arc::new(root_read.source.clone()),
    )
    .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?
    .with_symlink_route(symlink_route(&root_path, &root_dir));
    let root_module = ExplicitModuleManifest::module_id(&manifest.root)
        .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
    let mut assembler = DiscoverySourceAssembler::new_with_symlink_route(
        context.clone(),
        root_path.to_string_lossy(),
        root_canonical.to_string_lossy(),
        root_read.identity,
        root_read.fingerprint,
        Arc::new(root_read.source),
        symlink_route(&root_path, &root_dir),
    )
    .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
    let assembled_root = assembler
        .snapshot()
        .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?
        .source_revision()
        .root()
        .clone();
    if assembled_root != root_module {
        return Err(SourceLoadError::Message(format!(
            "Error: module manifest root {:?} does not match source identity {:?}",
            manifest.root,
            assembled_root.as_str()
        )));
    }

    let mut sources = BTreeMap::new();
    // The root was captured above from the caller's positional source. A
    // manifest repeats its logical identity and declared spelling so the
    // closure is self-describing, but it must not cause a second read of the
    // same file (which could observe a different generation mid-request).
    sources.insert(root_module.clone(), root_accepted.clone());
    for entry in &manifest.modules {
        check_supersession(supersession)?;
        let module = ExplicitModuleManifest::module_id(&entry.module)
            .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
        let requested = manifest_base.join(&entry.path);
        if module == root_module {
            let declared = normalize_lexical_path(&requested);
            if declared != root_path {
                return Err(SourceLoadError::Message(format!(
                    "Error: manifest root path '{}' does not match the requested root '{}'",
                    requested.display(),
                    root_path.display()
                )));
            }
            continue;
        }
        if source_manifest
            .as_ref()
            .is_some_and(|manifest| !manifest.declares_path_without_probe(&requested))
        {
            return Err(SourceLoadError::Message(format!(
                "Error: manifest module {:?} is not declared by the source manifest",
                entry.module
            )));
        }
        let canonical = fs::canonicalize(&requested).map_err(|error| {
            SourceLoadError::Message(format!(
                "Error reading manifest module {:?} at '{}': {error}",
                entry.module,
                requested.display()
            ))
        })?;
        if source_manifest
            .as_ref()
            .is_some_and(|manifest| !manifest.allows_canonical(&canonical))
        {
            return Err(SourceLoadError::Message(format!(
                "Error: manifest module {:?} escapes the source manifest",
                entry.module
            )));
        }
        if !canonical.is_file() {
            return Err(SourceLoadError::Message(format!(
                "Error: manifest module {:?} is not a regular source file",
                entry.module
            )));
        }
        let read = stable_read_to_string(&canonical).map_err(|error| {
            SourceLoadError::Message(format!("Error reading {}: {error:?}", requested.display()))
        })?;
        check_supersession(supersession)?;
        let accepted = AcceptedImportSource::new(
            Arc::from(
                normalize_lexical_path_at(&requested, request.path_context.working_directory())
                    .to_string_lossy()
                    .into_owned(),
            ),
            Arc::from(canonical.to_string_lossy().into_owned()),
            read.identity,
            read.fingerprint,
            Arc::new(read.source),
        )
        .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?
        .with_symlink_route(symlink_route(&requested, &root_dir));
        let admitted = assembler
            .add_explicit_with_symlink_route_and_module(
                accepted.requested_path(),
                accepted.canonical_path(),
                accepted.metadata_identity(),
                accepted.metadata_fingerprint(),
                accepted.source().clone(),
                accepted.symlink_route().to_vec().into(),
            )
            .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
        if admitted != module {
            return Err(SourceLoadError::Message(format!(
                "Error: manifest module identity {:?} does not match the identity {:?} admitted from '{}'",
                entry.module,
                admitted.as_str(),
                requested.display()
            )));
        }
        if sources.insert(module.clone(), accepted).is_some() {
            return Err(SourceLoadError::Message(format!(
                "Error: duplicate module identity {:?}",
                entry.module
            )));
        }
    }
    if !manifest.std_requirements.is_empty() {
        let Some(std_root) = std_root.as_deref() else {
            return Err(SourceLoadError::Message(
                "Error: explicit module manifest requires --manifest-std-root".into(),
            ));
        };
        for requirement in &manifest.std_requirements {
            check_supersession(supersession)?;
            let requested = std_root.join(requirement);
            if source_manifest
                .as_ref()
                .is_some_and(|manifest| !manifest.declares_path_without_probe(&requested))
            {
                return Err(SourceLoadError::Message(format!(
                    "Error: standard-library requirement {:?} is not declared by the source manifest",
                    requirement
                )));
            }
            let canonical = fs::canonicalize(&requested).map_err(|error| {
                SourceLoadError::Message(format!(
                    "Error reading standard-library requirement {:?}: {error}",
                    requirement
                ))
            })?;
            if source_manifest
                .as_ref()
                .is_some_and(|manifest| !manifest.allows_canonical(&canonical))
            {
                return Err(SourceLoadError::Message(format!(
                    "Error: standard-library requirement {:?} escapes the source manifest",
                    requirement
                )));
            }
            if !canonical.starts_with(std_root) || !canonical.is_file() {
                return Err(SourceLoadError::Message(format!(
                    "Error: standard-library requirement {:?} is outside the supplied root or is not a file",
                    requirement
                )));
            }
            let read = stable_read_to_string(&canonical).map_err(|error| {
                SourceLoadError::Message(format!(
                    "Error reading {}: {error:?}",
                    requested.display()
                ))
            })?;
            check_supersession(supersession)?;
            let requested =
                normalize_lexical_path_at(&requested, request.path_context.working_directory());
            let accepted = AcceptedImportSource::new(
                Arc::from(requested.to_string_lossy().into_owned()),
                Arc::from(canonical.to_string_lossy().into_owned()),
                read.identity,
                read.fingerprint,
                Arc::new(read.source),
            )
            .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?
            .with_symlink_route(symlink_route(&requested, std_root));
            let module = assembler
                .add_explicit_with_symlink_route_and_module(
                    accepted.requested_path(),
                    accepted.canonical_path(),
                    accepted.metadata_identity(),
                    accepted.metadata_fingerprint(),
                    accepted.source().clone(),
                    accepted.symlink_route().to_vec().into(),
                )
                .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
            if sources.insert(module, accepted).is_some() {
                return Err(SourceLoadError::Message(format!(
                    "Error: duplicate standard-library requirement {:?}",
                    requirement
                )));
            }
        }
    }
    let mut bindings = BTreeMap::new();
    for entry in &manifest.imports {
        let importer = manifest_reference_module(&entry.importer, &sources)?;
        let target = entry
            .target
            .as_deref()
            .map(|target| manifest_reference_module(target, &sources))
            .transpose()?;
        if let Some(target) = &target
            && !sources.contains_key(target)
        {
            return Err(SourceLoadError::Message(format!(
                "Error: manifest import target {:?} is not declared",
                entry.target
            )));
        }
        if bindings
            .insert(
                (importer.as_str().to_owned(), entry.literal.clone()),
                target,
            )
            .is_some()
        {
            return Err(SourceLoadError::Message(format!(
                "Error: duplicate import binding ({:?}, {:?})",
                entry.importer, entry.literal
            )));
        }
    }
    // Reachability is checked from the serialized edge set before any semantic
    // query is allowed to see the snapshot. Unused entries remain inert and are
    // rejected as an incomplete/stale closure rather than becoming roots.
    let mut adjacency = BTreeMap::<String, Vec<String>>::new();
    for ((importer, _), target) in &bindings {
        if let Some(target) = target {
            adjacency
                .entry(importer.clone())
                .or_default()
                .push(target.as_str().to_owned());
        }
    }
    let mut reachable = std::collections::BTreeSet::from([root_module.as_str().to_owned()]);
    let mut pending = vec![root_module.as_str().to_owned()];
    while let Some(importer) = pending.pop() {
        if let Some(targets) = adjacency.get(&importer) {
            for target in targets {
                if reachable.insert(target.clone()) {
                    pending.push(target.clone());
                }
            }
        }
    }
    if sources
        .keys()
        .any(|module| !module.is_trusted_standard_library() && !reachable.contains(module.as_str()))
    {
        return Err(SourceLoadError::Message(
            "Error: explicit module manifest contains an unused module entry".into(),
        ));
    }

    let context = context
        .with_explicit_manifest(manifest.imports.iter().map(|entry| {
            let importer = manifest_reference_module(&entry.importer, &sources)
                .expect("manifest validation and capture checked importer");
            let target = bindings
                .get(&(importer.as_str().to_owned(), entry.literal.clone()))
                .cloned()
                .flatten();
            ExplicitImportBinding::new(importer, entry.literal.clone(), target)
        }))
        .map_err(source_load_compiler_error)?;
    // The initial assembler derived every identity while admitting the fresh
    // reads. Rebuild its in-memory index under the final typed-origin context;
    // no source is read again, and every rebuilt identity is checked against
    // the one the manifest loader already admitted.
    let mut bound_assembler = DiscoverySourceAssembler::new_with_symlink_route(
        context.clone(),
        root_accepted.requested_path(),
        root_accepted.canonical_path(),
        root_accepted.metadata_identity(),
        root_accepted.metadata_fingerprint(),
        root_accepted.source().clone(),
        root_accepted.symlink_route().to_vec().into(),
    )
    .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
    for (module, accepted) in &sources {
        if module == &root_module {
            continue;
        }
        let admitted = bound_assembler
            .add_explicit_with_symlink_route_and_module(
                accepted.requested_path(),
                accepted.canonical_path(),
                accepted.metadata_identity(),
                accepted.metadata_fingerprint(),
                accepted.source().clone(),
                accepted.symlink_route().to_vec().into(),
            )
            .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
        if admitted != *module {
            return Err(SourceLoadError::Message(format!(
                "Error: captured module identity {:?} changed to {:?} while binding the manifest",
                module.as_str(),
                admitted.as_str()
            )));
        }
    }
    let mut assembler = bound_assembler;
    let explicit = ExplicitManifestInput { bindings };
    let mut failed_reads = FailedReads::new();
    let close = drive_import_discovery_to_close(
        &mut assembler,
        staging,
        &context,
        None,
        None,
        Some(&explicit),
        None,
        None,
        &mut failed_reads,
        DiscoveryControl::superseding(supersession),
    )?;
    #[cfg(test)]
    fire_explicit_candidate_close_hook();
    let read_manifest = assembler.accepted_read_manifest();
    Ok(ExplicitManifestCandidate {
        source_snapshot: close.snapshot,
        resolution: SourceResolutionInputs {
            root_path,
            root_display_path: request.root_source.to_owned(),
            context,
        },
        attempted_reads: attempted_reads_of(&read_manifest, &failed_reads),
        read_manifest,
        observed_absent_paths: close.observed_absent_paths,
        revision: close.closed,
        #[cfg(test)]
        input_revision: close.input_revision,
        #[cfg(test)]
        witness_discharge: close.witness_discharge,
        assembler,
        std_root: std_root.clone(),
        source_manifest,
        explicit_manifest_path: Some(manifest_path),
        explicit_manifest_fingerprint: Some(manifest_fingerprint),
        explicit_manifest_std_root: configured_std_root,
        explicit_source_manifest_path: request
            .source_manifest_path
            .map(|path| request.path_context.anchor(Path::new(path))),
        witness: close.witness,
    })
}

#[derive(Debug)]
pub(crate) struct ImportDiscoveryResult {
    pub(crate) source_snapshot: SourceSnapshot,
    /// Immutable, normalized inputs used by every compiler discovery plan.
    pub(crate) resolution: SourceResolutionInputs,
    /// Canonical physical reads accepted while assembling `source_snapshot`.
    pub(crate) read_manifest: AcceptedReadManifest,
    /// Candidate paths observed absent while resolving the committed import
    /// graph. These negative observations are load-bearing when a later
    /// candidate won resolution, because creating one changes that winner.
    observed_absent_paths: Vec<PathBuf>,
    /// Every physical read the most recent observation attempt accepted,
    /// whether or not that attempt went on to commit.
    ///
    /// This is deliberately not part of the committed closure: `watch_inputs`
    /// stays the exact accepted-read closure a successful revision was built
    /// from, which is what `--emit deps` and the cycle's change monitor mean.
    /// This is the weaker, wider thing — what the loader looked at last — and
    /// the watcher reads it to tell one failing revision from the next
    /// (RUE-2103).
    attempted_reads: Vec<AttemptedRead>,
    /// Canonical import topology and diagnostics published by the compiler.
    pub(crate) revision: Arc<ImportDiscoveryView>,
    #[cfg(test)]
    pub(crate) input_revision: ImportInputRevision,
    /// How this discovery discharged its ADR-0075 closing witness. Read by the
    /// falsifier tests that pin both the cumulative proof and its fallback.
    #[cfg(test)]
    pub(crate) witness_discharge: WitnessDischarge,
    pub(crate) session: CompilerSession,
    /// Acquisition context threaded out for the host park/retry loop
    /// (`acquire_reached_toolchain_modules`). Host filesystem access lives
    /// outside snapshot/query evaluation, so the loop owns the assembler and read
    /// policy directly; the compiler only issues typed demands and verifies
    /// strictly-additive successors from records.
    assembler: DiscoverySourceAssembler,
    /// The standard-library root a demanded trusted module resolves against, or
    /// `None` when no toolchain std is configured.
    std_root: Option<PathBuf>,
    /// The client's anchored route, retained independently of its current
    /// physical target so a symlink retarget is observed on the next request.
    pub(crate) configured_std_root: Option<PathBuf>,
    /// The read policy trusted-module acquisition obeys (same authority as an
    /// ordinary import read), or `None` when unrestricted.
    source_manifest: Option<SourceManifest>,
    /// Explicit manifest origin retained for warm reloads.
    pub(crate) explicit_manifest_path: Option<PathBuf>,
    pub(crate) explicit_manifest_fingerprint: Option<WatchFingerprint>,
    pub(crate) explicit_source_manifest_path: Option<PathBuf>,
    /// The empty rooted closure witness of the current committed close — the
    /// frontier a same-generation trusted-toolchain successor continues from.
    witness: ImportDemandFrontier,
}

impl ImportDiscoveryResult {
    fn from_explicit_candidate(
        candidate: ExplicitManifestCandidate,
        session: CompilerSession,
    ) -> Self {
        let ExplicitManifestCandidate {
            source_snapshot,
            resolution,
            read_manifest,
            observed_absent_paths,
            attempted_reads,
            revision,
            #[cfg(test)]
            input_revision,
            #[cfg(test)]
            witness_discharge,
            assembler,
            std_root,
            source_manifest,
            explicit_manifest_path,
            explicit_manifest_fingerprint,
            explicit_manifest_std_root,
            explicit_source_manifest_path,
            witness,
        } = candidate;
        Self {
            source_snapshot,
            resolution,
            read_manifest,
            observed_absent_paths,
            attempted_reads,
            revision,
            #[cfg(test)]
            input_revision,
            #[cfg(test)]
            witness_discharge,
            session,
            assembler,
            std_root,
            configured_std_root: explicit_manifest_std_root,
            source_manifest,
            explicit_manifest_path,
            explicit_manifest_fingerprint,
            explicit_source_manifest_path,
            witness,
        }
    }

    pub(crate) fn install_explicit_candidate(&mut self, candidate: ExplicitManifestCandidate) {
        candidate.install_into(self);
    }
}

impl ExplicitManifestCandidate {
    fn install_into(self, state: &mut ImportDiscoveryResult) {
        state.source_snapshot = self.source_snapshot;
        state.resolution = self.resolution;
        state.read_manifest = self.read_manifest;
        state.observed_absent_paths = self.observed_absent_paths;
        state.attempted_reads = self.attempted_reads;
        state.revision = self.revision;
        #[cfg(test)]
        {
            state.input_revision = self.input_revision;
            state.witness_discharge = self.witness_discharge;
        }
        state.assembler = self.assembler;
        state.std_root = self.std_root;
        state.source_manifest = self.source_manifest;
        state.explicit_manifest_path = self.explicit_manifest_path;
        state.explicit_manifest_fingerprint = self.explicit_manifest_fingerprint;
        state.configured_std_root = self.explicit_manifest_std_root;
        state.explicit_source_manifest_path = self.explicit_source_manifest_path;
        state.witness = self.witness;
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SourceResolutionInputs {
    pub(crate) root_path: PathBuf,
    pub(crate) root_display_path: String,
    pub(crate) context: ImportDiscoveryContext,
}

impl ImportDiscoveryResult {
    /// Observe one declared test candidate (ADR-0083 §1) under exactly the
    /// read policy an import read obeys, without recording it as an accepted
    /// read.
    ///
    /// The decision order mirrors `execute_import_request_uncancelled`: a
    /// `--source-manifest` that does not declare the spelling denies the read
    /// before the filesystem is touched; a missing file is `Absent`; a
    /// canonical file the manifest does not allow, a non-file, an I/O failure,
    /// or invalid UTF-8 is `Unreadable` with the reason. Nothing here joins the
    /// accepted-read manifest or the watch closure: a candidate is not an input
    /// of the program being built, so it must not appear in `--emit deps`, and
    /// the compiler publishes it as its own revisioned input leaf instead.
    pub(crate) fn read_test_candidate(&self, requested: &Path) -> TestCandidateOutcome {
        let manifest = self.source_manifest.as_ref();
        if manifest.is_some_and(|manifest| !manifest.declares_path_without_probe(requested)) {
            return TestCandidateOutcome::Unreadable(Arc::from("outside the source manifest"));
        }
        match fs::canonicalize(requested) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                TestCandidateOutcome::Absent
            }
            Err(error) => TestCandidateOutcome::Unreadable(Arc::from(error.to_string())),
            Ok(canonical)
                if manifest.is_some_and(|manifest| !manifest.allows_canonical(&canonical)) =>
            {
                TestCandidateOutcome::Unreadable(Arc::from("outside the source manifest"))
            }
            Ok(canonical) if !canonical.is_file() => {
                TestCandidateOutcome::Unreadable(Arc::from("not a regular file"))
            }
            Ok(canonical) => match fs::read(&canonical) {
                Err(error) => TestCandidateOutcome::Unreadable(Arc::from(error.to_string())),
                Ok(bytes) => match String::from_utf8(bytes) {
                    Ok(text) => TestCandidateOutcome::Present(Arc::from(text)),
                    Err(error) => TestCandidateOutcome::Unreadable(Arc::from(error.to_string())),
                },
            },
        }
    }

    /// What the most recent observation attempt read, successful or failed.
    pub(crate) fn attempted_reads(&self) -> &[AttemptedRead] {
        &self.attempted_reads
    }

    pub(crate) fn watch_inputs(&self) -> Vec<WatchInput> {
        let mut paths =
            Vec::with_capacity(self.read_manifest.len() + self.observed_absent_paths.len() + 1);
        for entry in self.read_manifest.iter() {
            let source = self
                .source_snapshot
                .shared_source_for_module(entry.module())
                .expect("an accepted read has source bytes in the committed snapshot");
            let fingerprint = WatchFingerprint::from_bytes(source.as_bytes());
            let requested = PathBuf::from(entry.requested_path());
            paths.push(WatchInput::new_with_symlink_route(
                requested.clone(),
                PathBuf::from(entry.canonical_path()),
                fingerprint,
                self.resolution
                    .context
                    .boundary_for_requested(&requested)
                    .to_path_buf(),
                Arc::from(entry.symlink_route().to_vec()),
            ));
            // Std module reads use the captured physical root for trusted
            // identities. Its configured route also selected those bytes:
            // retain that alias as a guard so watch polling and client
            // publication notice a retarget before the next host reload.
            // Both guards share the accepted file's canonical fingerprint.
            if let (Some(configured), Some(captured)) = (&self.configured_std_root, &self.std_root)
                && configured != captured
                && let Ok(relative) = requested.strip_prefix(captured)
            {
                paths.push(WatchInput::new(
                    configured.join(relative),
                    PathBuf::from(entry.canonical_path()),
                    fingerprint,
                ));
            }
        }
        paths.extend(
            self.observed_absent_paths
                .iter()
                .cloned()
                .map(WatchInput::expected_absence),
        );
        if let (Some(configured), Some(captured)) = (&self.configured_std_root, &self.std_root)
            && configured != captured
        {
            paths.extend(self.observed_absent_paths.iter().filter_map(|path| {
                path.strip_prefix(captured)
                    .ok()
                    .map(|relative| WatchInput::expected_absence(configured.join(relative)))
            }));
        }
        if let Some(manifest) = &self.source_manifest {
            paths.push(WatchInput::new(
                manifest.path.clone(),
                manifest.path.clone(),
                manifest.content_hash,
            ));
        }
        if let (Some(path), Some(fingerprint)) = (
            &self.explicit_manifest_path,
            self.explicit_manifest_fingerprint,
        ) {
            paths.push(WatchInput::new(path.clone(), path.clone(), fingerprint));
        }
        paths.sort_by(|left, right| {
            left.requested_path()
                .cmp(right.requested_path())
                .then_with(|| left.canonical_path().cmp(right.canonical_path()))
        });
        paths.dedup();
        paths
    }
}

/// The closed import-discovery revision produced by
/// [`drive_import_discovery_to_close`].
struct ClosedDiscovery {
    /// The closed source snapshot.
    snapshot: SourceSnapshot,
    /// The committed closed discovery view.
    closed: Arc<ImportDiscoveryView>,
    /// The final import input revision of this close. Read only by the test-only
    /// `ImportDiscoveryResult::input_revision` frontier-round assertions.
    #[cfg_attr(not(test), allow(dead_code))]
    input_revision: ImportInputRevision,
    /// Candidate paths whose absence was observed by this closed revision.
    observed_absent_paths: Vec<PathBuf>,
    /// The final empty rooted frontier that witnessed closure — the closure
    /// witness a same-generation trusted-toolchain successor continues from.
    witness: ImportDemandFrontier,
    /// How the ADR-0075 closing witness was discharged: proven from the
    /// cumulative coverage record, or fallen back to the whole-plan rooting.
    /// Read only by the falsifier tests that pin both paths as reachable.
    #[cfg_attr(not(test), allow(dead_code))]
    witness_discharge: WitnessDischarge,
}

// Test-only falsifier for the ADR-0075 cumulative witness: when armed, drop
// one occurrence from the coverage record just before the closing check, so
// the record can no longer prove it covers the plan.
//
// The witness is sound because the union of every round's roots is the whole
// final plan by construction, which means the fallback is unreachable in
// ordinary discovery — and an unreachable fallback is one nobody notices has
// rotted. This forges the one condition that reaches it.
//
// Deliberately not a `mod`: `cli_executes_only_revision_pinned_compiler_frontiers`
// reads this file's production half as everything before the first
// `#[cfg(test)] mod`, and a test module here would hide the host boundaries
// below it from that gate.
#[cfg(test)]
thread_local! {
    static FORGE_UNCOVERED_PLAN_SEGMENT: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Arms the forge for the current thread; disarmed when dropped, so one test
/// cannot leak the condition into another.
#[cfg(test)]
struct ForgedUncoveredSegment;

#[cfg(test)]
impl ForgedUncoveredSegment {
    fn arm() -> Self {
        FORGE_UNCOVERED_PLAN_SEGMENT.with(|armed| armed.set(true));
        Self
    }
}

#[cfg(test)]
impl Drop for ForgedUncoveredSegment {
    fn drop(&mut self) {
        FORGE_UNCOVERED_PLAN_SEGMENT.with(|armed| armed.set(false));
    }
}

#[cfg(test)]
fn forge_uncovered_plan_segment(
    rooted: &mut std::collections::BTreeSet<rue_compiler::ImportOccurrenceKey>,
) {
    if FORGE_UNCOVERED_PLAN_SEGMENT.with(|armed| armed.replace(false))
        && let Some(first) = rooted.iter().next().cloned()
    {
        rooted.remove(&first);
    }
}

/// How one discovery discharged its closing witness (ADR-0075).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WitnessDischarge {
    /// Closures whose cumulative record already covered the plan, so the
    /// whole-plan rooting was not dispatched.
    pub(crate) cumulative: u32,
    /// Closures that fell back to the whole-plan rooting because the record
    /// could not prove coverage.
    pub(crate) reroot: u32,
}

/// Reach the parser-owned import fixed point by executing compiler-generated
/// filesystem requests. This driver owns only the read-policy checks and
/// physical observation transactions; the compiler owns recognition,
/// candidate order, identity assembly, closure, and canonical outcomes.
///
/// The CLI accepts exactly one root source (ADR-0046 / RUE-767); every other
/// file enters the compilation only through the root's `@import` graph, which
/// discovery loads below. There is therefore no set of "extra positional
/// sources" to reconcile against the import graph — the flat-mode surface that
/// once needed that reconciliation (RUE-434) was removed.
///
/// Drive parser-owned import discovery to its fixed point and close it against
/// the current `assembler` source set, committing a closed import-discovery
/// revision in `staging`. Returns the closed source snapshot, its committed
/// discovery view, the final import input revision, and the empty rooted closure
/// witness.
///
/// `continuation` selects the request generation. `None` begins a fresh
/// external-input observation generation (the initial close) and roots its FIRST
/// round in the whole plan. `Some(revision)` is a SAME-GENERATION re-close on a
/// strictly-additive successor already published into `revision`: it never begins
/// a new generation — doing so would defeat the same-generation guarantee the
/// trusted-toolchain continuation relies on.
///
/// `reclose` is `Some` (alongside a `continuation`) for a trusted-toolchain
/// re-close. It carries the opaque, compiler-derived successor-delta capability
/// (the host cannot choose or edit its module set) and the predecessor module
/// set. A trusted std leaf such as `strbuf.rue` DOES carry import edges (it
/// imports `option.rue`, `arraybuf.rue`, `rawbuf.rue`), so the re-close must
/// discover them; but the predecessor graph already closed valid and its ledger
/// is carried unchanged. The re-close therefore roots its discovery frontier ONLY
/// in import occurrences owned by modules added since the predecessor close
/// (`strbuf` and, transitively, `arraybuf`/`rawbuf`). A predecessor module's
/// import occurrences are never re-rooted or re-resolved: the re-close continues
/// from the verified closed predecessor graph rather than rebuilding it, so
/// acquisition cost is O(new leaves), not O(existing import topology).
///
/// This loop is the owner of "which occurrences are still open", because it is
/// the only place that knows the ROUND structure: it holds the plan sequence,
/// the previous round's frontier, and the decision to stop. The compiler owns
/// both halves of the answer as immutable derived values — the plan's own delta
/// segment and the frontier's own fanout (`plan_round_roots`) — so the host
/// contributes no membership claim of its own and the frontier's fail-closed
/// plan-membership guard still checks every root it is handed.
struct ReClose<'a> {
    delta: &'a TrustedSuccessorDelta,
}

/// How many times one ordinary discovery round may re-run its wave because a
/// source it read changed before the wave published.
///
/// A wave re-run is bounded rather than unlimited: a source being rewritten in a
/// loop must surface as a fail-closed error instead of spinning discovery
/// forever. The bound is generous — a real editor save races one wave at most.
const WAVE_STAMP_RETRIES: u32 = 4;

#[cfg(test)]
thread_local! {
    /// Test hook fired between a wave's last read and its stamp verification, so
    /// a test can rewrite a source inside the exact window the atomicity
    /// contract covers.
    static WAVE_PUBLISH_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    /// Test hook fired after one import stage has selected its provisional
    /// parse terminal, before any frontier or close may consume it.
    static IMPORT_STAGE_HOOK: std::cell::RefCell<Option<Box<dyn FnMut(ImportInputRevision)>>> =
        const { std::cell::RefCell::new(None) };
    /// Test hook fired after close has published a failed candidate attempt but
    /// before the retained host decides whether that failure was superseded.
    static IMPORT_FAILED_CLOSE_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    /// Test hook fired after all import work is assembled but before the final
    /// accepted-read route validation and close.
    static IMPORT_PRE_CLOSE_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    /// Test hook fired after a successful close has been copied into every
    /// host-visible field, immediately before superseding callers observe the
    /// commit boundary.
    static IMPORT_COMMIT_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    /// Test hook fired after an explicit candidate's session close commits,
    /// before the retained host installs the candidate's visible fields.
    static EXPLICIT_CANDIDATE_CLOSE_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    /// Waves discarded by that verification and re-run.
    static WAVE_STAMP_RERUNS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn fire_wave_publish_hook() {
    WAVE_PUBLISH_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

#[cfg(test)]
fn fire_import_stage_hook(input_revision: ImportInputRevision) {
    IMPORT_STAGE_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(input_revision);
        }
    });
}

#[cfg(test)]
fn fire_import_failed_close_hook() {
    IMPORT_FAILED_CLOSE_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

#[cfg(test)]
fn fire_import_pre_close_hook() {
    IMPORT_PRE_CLOSE_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

#[cfg(test)]
pub(crate) fn set_import_pre_close_hook(hook: Option<Box<dyn FnMut()>>) {
    IMPORT_PRE_CLOSE_HOOK.with(|slot| *slot.borrow_mut() = hook);
}

#[cfg(test)]
fn fire_import_commit_hook() {
    IMPORT_COMMIT_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

#[cfg(test)]
fn fire_explicit_candidate_close_hook() {
    EXPLICIT_CANDIDATE_CLOSE_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

#[cfg(test)]
pub(crate) fn set_explicit_candidate_close_hook(hook: Option<Box<dyn FnMut()>>) {
    EXPLICIT_CANDIDATE_CLOSE_HOOK.with(|slot| *slot.borrow_mut() = hook);
}

/// Whether every source the wave read still has the exact physical identity and
/// metadata stamp it was read with.
///
/// A wave publishes one revision covering reads taken over its whole closure, so
/// the window between its first read and its publication is wider than a single
/// hop's. Verifying the whole batch here, fail-closed, is what makes that window
/// safe: a revision can never mix a stale read with a fresh one, because a single
/// disagreement discards the wave and re-runs it.
fn accepted_path_is_stable(
    context: &ImportDiscoveryContext,
    requested_path: &str,
    canonical_path: &str,
    expected_route: &[PhysicalFileIdentity],
    expected_identity: PhysicalFileIdentity,
    expected_fingerprint: FileMetadataFingerprint,
) -> bool {
    let requested = Path::new(requested_path);
    let canonical = Path::new(canonical_path);
    let boundary = context.boundary_for_requested(requested);
    let route_before = symlink_route(requested, boundary);
    let observed_canonical = fs::canonicalize(requested).ok();
    let observed_metadata = fs::metadata(canonical).ok();
    let route_after = symlink_route(requested, boundary);
    route_before.as_ref() == expected_route
        && route_after.as_ref() == expected_route
        && observed_canonical.as_deref() == Some(canonical)
        && observed_metadata.is_some_and(|metadata| {
            physical_file_identity(&metadata) == expected_identity
                && file_metadata_fingerprint(&metadata) == expected_fingerprint
        })
}

fn wave_reads_are_stable(wave: &ImportDiscoveryWave, context: &ImportDiscoveryContext) -> bool {
    wave.accepted_reads().iter().all(|source| {
        accepted_path_is_stable(
            context,
            source.requested_path(),
            source.canonical_path(),
            source.symlink_route(),
            source.metadata_identity(),
            source.metadata_fingerprint(),
        )
    })
}

fn accepted_manifest_reads_are_stable(
    manifest: &AcceptedReadManifest,
    context: &ImportDiscoveryContext,
) -> bool {
    manifest.iter().all(|entry| {
        accepted_path_is_stable(
            context,
            entry.requested_path(),
            entry.canonical_path(),
            entry.symlink_route(),
            entry.metadata_identity(),
            entry.metadata_fingerprint(),
        )
    })
}

/// Resolve one discovery wave to its fixed point and publish it as one revision.
///
/// Returns the successor revision and the batch frontier the next round
/// continues from — the wave's whole fanout, so the next round re-roots exactly
/// the occurrences the wave demanded answers for.
#[allow(clippy::too_many_arguments)]
fn run_import_wave(
    assembler: &mut DiscoverySourceAssembler,
    staging: &mut CompilerSession,
    input_revision: ImportInputRevision,
    plan: &ImportDiscoveryPlan,
    frontier: &ImportDemandFrontier,
    source_manifest: Option<&SourceManifest>,
    reobserved_reads: Option<&AHashMap<String, AcceptedImportSource>>,
    explicit_manifest: Option<&ExplicitManifestInput>,
    failed_reads: &mut FailedReads,
    control: DiscoveryControl<'_>,
) -> Result<(ImportInputRevision, ImportDemandFrontier), SourceLoadError> {
    for attempt in 0..=WAVE_STAMP_RETRIES {
        control.checkpoint()?;
        let accepted_reads = assembler.accepted_read_manifest();
        let mut wave = begin_import_wave_with_accepted_reads(
            staging,
            input_revision,
            plan,
            frontier,
            &accepted_reads,
        )
        .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
        while !wave.is_complete() {
            control.checkpoint()?;
            let observations = wave
                .requests()
                .iter()
                .cloned()
                .map(|request| {
                    execute_import_request(
                        request,
                        source_manifest,
                        reobserved_reads,
                        failed_reads,
                        control,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            extend_import_wave(staging, &mut wave, observations)
                .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
            control.checkpoint()?;
        }
        #[cfg(test)]
        fire_wave_publish_hook();
        control.checkpoint()?;
        if !accepted_manifest_reads_are_stable(&accepted_reads, plan.context()) {
            if reobserved_reads.is_some() || control.supersession.is_some() {
                return Err(SourceLoadError::Superseded);
            }
            return Err(SourceLoadError::Message(
                "Error: a previously accepted source route changed during import discovery"
                    .to_owned(),
            ));
        }
        if explicit_manifest.is_none() && !wave_reads_are_stable(&wave, plan.context()) {
            // A retained request's observations were captured before this wave.
            // Retrying the same frozen map would only rediscover the obsolete
            // route; abort the request so the next watch cycle re-observes it.
            if reobserved_reads.is_some() {
                return Err(SourceLoadError::Superseded);
            }
            #[cfg(test)]
            WAVE_STAMP_RERUNS.with(|count| count.set(count.get() + 1));
            if attempt == WAVE_STAMP_RETRIES {
                return Err(SourceLoadError::Message(format!(
                    "Error: a source read during import discovery kept changing across {} wave attempts",
                    WAVE_STAMP_RETRIES + 1
                )));
            }
            // Nothing was assembled or published, so the retry re-reads the same
            // compiler-produced operations against the settled filesystem.
            continue;
        }
        assembler
            .add_wave_reads(&wave)
            .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
        control.checkpoint()?;
        let successor_snapshot = assembler
            .snapshot()
            .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
        control.checkpoint()?;
        return publish_import_wave(
            staging,
            wave,
            &successor_snapshot,
            assembler.accepted_read_manifest(),
        )
        .map_err(|error| SourceLoadError::Message(format!("Error: {error}")));
    }
    unreachable!("the wave retry loop returns or fails on its last attempt")
}

/// Fail promptly with [`SourceLoadError::Superseded`] once the caller's
/// probe reports that a newer source revision replaced the bytes this
/// discovery attempt is reading (RUE-1830). `None` keeps every check a no-op
/// for one-shot loads.
fn check_supersession(supersession: Option<&dyn Fn() -> bool>) -> Result<(), SourceLoadError> {
    if supersession.is_some_and(|probe| probe()) {
        return Err(SourceLoadError::Superseded);
    }
    Ok(())
}

fn drive_import_discovery_to_close(
    assembler: &mut DiscoverySourceAssembler,
    staging: &mut CompilerSession,
    context: &ImportDiscoveryContext,
    source_manifest: Option<&SourceManifest>,
    reobserved_reads: Option<&AHashMap<String, AcceptedImportSource>>,
    explicit_manifest: Option<&ExplicitManifestInput>,
    continuation: Option<ImportInputRevision>,
    reclose: Option<ReClose<'_>>,
    failed_reads: &mut FailedReads,
    control: DiscoveryControl<'_>,
) -> Result<ClosedDiscovery, SourceLoadError> {
    control.checkpoint()?;
    // Exactly one import-input request is opened per external request, here,
    // before the frontier loop below. Rounds inside that loop publish overlay
    // successors which inherit this request's compatibility token, so the whole
    // discovery of one program observes one filesystem regime. A long-lived
    // filesystem host must populate `reobserved_reads` from the previous rooted
    // closure before entering this function.
    let mut input_revision = match continuation {
        Some(revision) => revision,
        None => {
            let initial_snapshot = assembler
                .snapshot()
                .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
            begin_import_input_request(
                staging,
                &initial_snapshot,
                context.clone(),
                assembler.accepted_read_manifest(),
            )
            .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?
        }
    };
    let final_plan;
    let final_ledger;
    let witness;
    // The previous round's frontier, once there is one. It names the exact
    // occurrences whose host answers arrive this round and which may therefore
    // demand another candidate; every other occurrence already in the plan was
    // conclusive when that frontier was built and stays conclusive for the whole
    // request generation.
    let mut previous_frontier: Option<ImportDemandFrontier> = None;
    // Every occurrence this discovery has rooted, across all its rounds. This is
    // the ADR-0075 cumulative coverage record that lets the closing witness be
    // proven rather than re-dispatched; see the closing debt below.
    let mut rooted_occurrences: std::collections::BTreeSet<rue_compiler::ImportOccurrenceKey> =
        std::collections::BTreeSet::new();
    // How the closing witness was discharged, for the falsifier: proven from the
    // record, or fallen back to the whole-plan rooting.
    let mut cumulative_witness_closures = 0_u32;
    let mut reroot_witness_closures = 0_u32;
    loop {
        // A newer revision supersedes this attempt between rounds. The same
        // control is also checked around every accepted physical read and
        // before publication, bounding stale work without publishing it.
        control.checkpoint()?;
        // One frontier round: plan and frontier construction (which owns the
        // canonical parse of everything read so far), then the host reads that
        // answer the frontier's requests. Both halves are timed so a discovery
        // regression is localized to compiler planning or to filesystem I/O.
        let _round_span = tracing::info_span!("import_discovery_round").entered();
        let plan_span = tracing::info_span!("import_plan").entered();
        let (snapshot, ledger) = {
            let _span = tracing::info_span!("import_revision_inputs").entered();
            let snapshot = assembler
                .snapshot()
                .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
            let ledger = import_observation_ledger(staging, input_revision)
                .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
            (snapshot, ledger)
        };
        // A trusted-toolchain successor stages from the compiler-published view
        // itself; the host supplies only the opaque capability. The assembler's
        // snapshot/manifest reach the compiler solely through the verified
        // observation-batch publication.
        let staged = {
            let _span = tracing::info_span!("import_stage").entered();
            match &reclose {
                Some(reclose) => stage_import_discovery_successor(staging, reclose.delta),
                None => stage_import_input_request(staging, input_revision),
            }
        };
        #[cfg(test)]
        fire_import_stage_hook(input_revision);
        control.checkpoint()?;
        let plan = match staged {
            Ok(plan) => plan,
            Err(errors) => {
                // Preserve the typed staging failure itself. In particular,
                // explicit closure validation aborts the open request before
                // returning, so consulting the session's predecessor
                // diagnostics here would lose or replace the stale-manifest
                // error.
                return Err(SourceLoadError::Compiler {
                    snapshot: Some(snapshot),
                    errors,
                });
            }
        };
        if let Some(explicit_manifest) = explicit_manifest {
            explicit_manifest.validate_plan(&plan)?;
        }
        // A trusted-toolchain re-close roots its frontier only in the plan's delta
        // occurrences — those owned by modules added since the predecessor close.
        // These come straight from the plan's delta segment, never by filtering the
        // merged predecessor plan.
        //
        // An ordinary round roots the same way once it has a predecessor round to
        // continue: the occurrences this round's stage added to the plan, plus the
        // ones the previous frontier demanded answers for. Rooting the WHOLE plan
        // every round instead re-dispatches a top-level `ResolveImport` request per
        // occurrence per round, which is quadratic in the depth of an import chain
        // while re-proving conclusions the ledger already fixed. The first round has
        // no predecessor, so it roots the whole plan.
        let mut roots = match (&reclose, &previous_frontier) {
            (Some(_), _) => plan_delta_roots(&plan),
            (None, None) => plan.demand_roots(),
            (None, Some(previous)) => plan_round_roots(&plan, previous),
        };
        // A round rooted in the open set proves only that the open set is
        // exhausted. The closure witness must mean more: it is what a
        // trusted-toolchain continuation verifies to accept that the predecessor
        // closed. So an ordinary discovery owes the whole plan exactly ONE more
        // rooting, taken when its open set first comes back empty; that whole-plan
        // frontier is the witness it closes on. A re-close owes nothing: its
        // predecessor graph is already closed and carried, and re-rooting it is
        // exactly the O(existing topology) work RUE-1112 removed.
        let mut closing_reroot_owed = reclose.is_none() && previous_frontier.is_some();
        let frontier = {
            let _span = tracing::info_span!("import_frontier").entered();
            loop {
                rooted_occurrences.extend(roots.occurrences().iter().cloned());
                let frontier = import_demand_frontier_for_roots(
                    staging,
                    input_revision,
                    &plan,
                    ImportDemandMode::Rooted,
                    &roots,
                )
                .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
                // Requests mean the round is not closing after all, so the debt
                // stands for a later round. Should the whole-plan rooting disagree
                // with the open set and produce requests, they are answered like
                // any other round's rather than dropped.
                if !frontier.requests().is_empty() || !closing_reroot_owed {
                    break frontier;
                }
                closing_reroot_owed = false;
                // ADR-0075: pay the closing debt from the cumulative record when
                // it already covers the plan. The first round roots the whole
                // plan, every later round roots what its stage added plus what
                // the previous frontier demanded, and the plan is append-only —
                // so the union across rounds is the whole final plan, and every
                // occurrence outside a round's roots was already conclusive for
                // the generation. Re-dispatching them proves nothing the record
                // does not already carry, and costs one root per plan occurrence
                // on every discovery.
                //
                // Fail-closed: if the record cannot prove coverage, the
                // whole-plan rooting runs exactly as before.
                let whole_plan = plan.demand_roots();
                #[cfg(test)]
                forge_uncovered_plan_segment(&mut rooted_occurrences);
                if whole_plan
                    .occurrences()
                    .iter()
                    .all(|occurrence| rooted_occurrences.contains(occurrence))
                {
                    cumulative_witness_closures += 1;
                    break frontier;
                }
                reroot_witness_closures += 1;
                roots = whole_plan;
            }
        };
        control.checkpoint()?;
        drop(plan_span);
        if frontier.requests().is_empty() {
            final_plan = plan;
            final_ledger = ledger;
            witness = frontier;
            break;
        }
        let _read_span =
            tracing::info_span!("import_read", phase = "source_discovery_and_parsing").entered();
        match &reclose {
            // A trusted-toolchain re-close keeps the hop-granular contract: its
            // frontier is rooted in the successor delta alone, its module set is
            // fixed by an opaque capability, and its failures are attributed per
            // leaf before the close folds them (RUE-1112).
            Some(_) => {
                let observations = frontier
                    .requests()
                    .iter()
                    .cloned()
                    .map(|request| {
                        execute_import_request(
                            request,
                            source_manifest,
                            reobserved_reads,
                            failed_reads,
                            control,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                control.checkpoint()?;
                // In a trusted-toolchain re-close every frontier request resolves
                // an `@import` edge owned by an appended leaf or a leaf newly
                // discovered from it (e.g. strbuf → arraybuf/rawbuf). These edges
                // are toolchain-internal, so a non-accepted observation there is an
                // environmental failure of THAT transitive leaf, not a program
                // error — attribute it to the exact failing module before the
                // outcome is folded into an opaque close diagnostic.
                if let Some(error) = classify_trusted_transitive_failure(context, &observations) {
                    return Err(error);
                }
                let mut next_ledger = ledger;
                for observation in observations.iter().cloned() {
                    next_ledger
                        .record(observation)
                        .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
                }
                // A successor adds its delta groups' accepted sources, never
                // re-feeding the predecessor plan through the winner map.
                assembler
                    .add_successor_plan_reads(&plan, &next_ledger)
                    .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
                if !accepted_manifest_reads_are_stable(&assembler.accepted_read_manifest(), context)
                {
                    if reobserved_reads.is_some() || control.supersession.is_some() {
                        return Err(SourceLoadError::Superseded);
                    }
                    return Err(SourceLoadError::Message(
                        "Error: a source route changed before trusted successor publication"
                            .to_owned(),
                    ));
                }
                let successor_snapshot = assembler
                    .snapshot()
                    .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
                input_revision = publish_import_observation_batch(
                    staging,
                    &frontier,
                    &successor_snapshot,
                    assembler.accepted_read_manifest(),
                    observations,
                )
                .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
                previous_frontier = Some(frontier);
            }
            // An ordinary round resolves its whole wave before publishing
            // (ADR-0075): the sources this frontier discovers are read, their own
            // import occurrences are resolved against the wave's running ledger,
            // and that repeats until the closure raises no further demand. Each hop
            // emits exactly the operations, in exactly the order, the round it
            // replaces would have emitted, so the ledger records the same reads in
            // the same order — only the publication count changes.
            None => {
                let (revision, published) = run_import_wave(
                    assembler,
                    staging,
                    input_revision,
                    &plan,
                    &frontier,
                    source_manifest,
                    reobserved_reads,
                    explicit_manifest,
                    failed_reads,
                    control,
                )?;
                input_revision = revision;
                previous_frontier = Some(published);
            }
        }
    }

    control.checkpoint()?;
    #[cfg(test)]
    fire_import_pre_close_hook();
    let _close_span = tracing::info_span!("import_discovery_close").entered();
    let snapshot = assembler
        .snapshot()
        .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
    if !accepted_manifest_reads_are_stable(&assembler.accepted_read_manifest(), context) {
        if reobserved_reads.is_some() || control.supersession.is_some() {
            return Err(SourceLoadError::Superseded);
        }
        return Err(SourceLoadError::Message(
            "Error: a source route changed before import discovery could close".to_owned(),
        ));
    }
    control.checkpoint()?;
    debug_assert_eq!(final_plan.source_revision(), snapshot.source_revision());
    // A trusted-toolchain successor closes over only the modules its opaque delta
    // capability authorizes, merging their topology into the committed
    // predecessor's closed graph; the initial close reduces the whole plan.
    let close_result = match &reclose {
        Some(reclose) => close_import_discovery_successor(staging, reclose.delta),
        None => close_import_input_request(staging, input_revision),
    };
    let closed = match close_result {
        Ok(closed) => closed,
        Err(errors) => {
            // A failed close is still pre-commit candidate state. If a newer
            // filesystem revision arrived while close was computing, report
            // supersession so the caller restores the exact committed request
            // rather than selecting diagnostics from the obsolete failure.
            #[cfg(test)]
            fire_import_failed_close_hook();
            control.checkpoint()?;
            let attempted = discovery_attempt(staging)
                .expect("failed closure publishes an attempted import revision");
            if DependencyEnvelope::from_closed_revision(&attempted).is_some() {
                // Missing and ambiguous resolution are structurally closed and
                // therefore have canonical topology for `--emit deps`. The
                // caller owns their one diagnostic rendering so the envelope
                // can be written first. All other failures have no topology.
                attempted
            } else {
                return Err(SourceLoadError::Compiler {
                    snapshot: Some(snapshot),
                    errors,
                });
            }
        }
    };
    // The exact ledger whose empty frontier authorized this close is already
    // in hand. Project the host's negative observations from that immutable
    // value before returning; no fallible session lookup may occur after the
    // compiler has committed but before the host installs the same close.
    let observed_absent_paths = final_ledger
        .iter()
        .filter(|observation| matches!(observation.status(), ImportObservationStatus::Absent))
        .map(|observation| PathBuf::from(observation.request().requested_path()))
        .collect::<Vec<_>>();
    Ok(ClosedDiscovery {
        snapshot,
        closed,
        input_revision,
        observed_absent_paths,
        witness,
        witness_discharge: WitnessDischarge {
            cumulative: cumulative_witness_closures,
            reroot: reroot_witness_closures,
        },
    })
}

#[cfg(test)]
pub(crate) fn discover_and_load_imports(
    root_source: &str,
    source_manifest: Option<SourceManifest>,
    std_root: Option<&Path>,
) -> Result<ImportDiscoveryResult, SourceLoadError> {
    let path_context = HostPathContext::capture().expect("test invocation directory exists");
    discover_and_load_imports_with_configuration(
        root_source,
        source_manifest,
        std_root,
        CompilerSessionConfig::default(),
        &path_context,
    )
}

#[cfg(test)]
fn discover_and_load_imports_with_configuration(
    root_source: &str,
    source_manifest: Option<SourceManifest>,
    std_root: Option<&Path>,
    compiler_config: CompilerSessionConfig,
    path_context: &HostPathContext,
) -> Result<ImportDiscoveryResult, SourceLoadError> {
    discover_and_load_imports_with_configuration_with_observations(
        root_source,
        source_manifest,
        std_root,
        compiler_config,
        path_context,
    )
    .map_err(|failure| failure.error)
}

fn discover_and_load_imports_with_configuration_with_observations(
    root_source: &str,
    source_manifest: Option<SourceManifest>,
    std_root: Option<&Path>,
    compiler_config: CompilerSessionConfig,
    path_context: &HostPathContext,
) -> Result<ImportDiscoveryResult, SourceLoadFailure> {
    // Validate the root source's span representability before discovery aliases
    // physical identities. With a single positional source there are no
    // duplicate CLI inputs left to detect here; discovery still recognizes
    // `main.rue` and `./main.rue` as the same physical source when one is
    // reached through the other's import graph.
    let physical_paths: AHashMap<_, _> =
        AHashMap::from([(FileId::new(1), root_source.to_string())]);
    let logical_paths: AHashMap<_, _> = AHashMap::from([(FileId::new(1), "root".to_string())]);
    if let Err(error) = SourceMetadata::new(FileId::new(1), physical_paths, logical_paths) {
        return Err(SourceLoadError::Compiler {
            snapshot: None,
            errors: CompileErrors::from(error),
        }
        .into());
    }

    let root_path =
        normalize_lexical_path_at(Path::new(root_source), path_context.working_directory());
    let root_dir = root_path
        .parent()
        .unwrap_or_else(|| Path::new("/"))
        .to_path_buf();
    // The CLI's empty RUE_STD_PATH spelling means that no toolchain std is
    // configured. Preserve that established contract before canonicalization:
    // canonicalizing `""` would otherwise turn it into the current project
    // directory and make the physical overlap guard reject ordinary projects.
    let configured_std_root: Option<PathBuf> = std_root
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| path_context.anchor(path));
    let std_root = configured_std_root.as_deref().map(capture_std_root);
    let canonicalize_root = || {
        fs::canonicalize(&root_path).map_err(|error| {
            SourceLoadError::Message(format!("Error reading {}: {error}", root_path.display()))
        })
    };
    // The compiler context retains the lexical project spelling for durable
    // caller identities, but the trust boundary is physical, so discovery is
    // given both spellings and applies its one overlap policy to each before it
    // can classify any source. Resolving the root physically is what produces
    // the second spelling, and only a configured toolchain needs it: the
    // no-std path keeps its established context-before-root-read order so watch
    // cycles do not change their fast publication timing.
    let root_canonical = if std_root.is_some() {
        Some(canonicalize_root()?)
    } else {
        None
    };
    let canonical_root_dir = root_canonical
        .as_deref()
        .and_then(Path::parent)
        .map(|directory| directory.to_string_lossy().into_owned());
    let policy_revision = source_manifest
        .as_ref()
        .map(SourceManifest::policy_revision)
        .unwrap_or_else(|| "unrestricted".into());
    let context = ImportDiscoveryContext::new(
        1,
        root_dir.to_string_lossy(),
        canonical_root_dir.as_deref(),
        std_root
            .as_deref()
            .map(|path| path.to_string_lossy())
            .as_deref(),
        policy_revision,
    )
    .map_err(source_load_compiler_error)?;
    let root_canonical = match root_canonical {
        Some(root_canonical) => root_canonical,
        None => canonicalize_root()?,
    };
    if source_manifest
        .as_ref()
        .is_some_and(|manifest| !manifest.allows_canonical(&root_canonical))
    {
        return Err(SourceLoadError::Message(
            "Error: root source escapes the source manifest after canonicalization".into(),
        )
        .into());
    }
    let root_read = stable_read_to_string(&root_canonical).map_err(|error| {
        SourceLoadError::Message(match error {
            StableReadError::Io(error) => format!("Error reading {}: {error}", root_path.display()),
            StableReadError::Changed => format!(
                "Error reading {}: source changed during read",
                root_path.display()
            ),
        })
    })?;
    let mut assembler = DiscoverySourceAssembler::new_with_symlink_route(
        context.clone(),
        root_path.to_string_lossy(),
        root_canonical.to_string_lossy(),
        root_read.identity,
        root_read.fingerprint,
        Arc::new(root_read.source),
        symlink_route(
            &root_path,
            root_path.parent().unwrap_or_else(|| Path::new("/")),
        ),
    )
    .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;

    let mut staging = CompilerSession::with_configuration(compiler_config);
    // Reach the parser-owned import fixed point and close. Trusted
    // toolchain-module acquisition (the compiler-rooted std `Option`/`StrBuf` a
    // reached fallible intrinsic needs but no `@import` pulls) is NOT done here:
    // it is driven by the host park/retry loop (`acquire_reached_toolchain_modules`)
    // against real reached-body semantic demands, so an unreachable helper never
    // forces a std read. This close threads its assembler, read policy, std root,
    // and closure witness out so that loop can satisfy demands and re-close in the
    // same request generation.
    let mut failed_reads = FailedReads::new();
    let close = match drive_import_discovery_to_close(
        &mut assembler,
        &mut staging,
        &context,
        source_manifest.as_ref(),
        None,
        None,
        None,
        None,
        &mut failed_reads,
        DiscoveryControl::default(),
    ) {
        Ok(close) => close,
        Err(error) => {
            return Err(SourceLoadFailure {
                error,
                attempted_reads: attempted_reads_of(
                    &assembler.accepted_read_manifest(),
                    &failed_reads,
                ),
            });
        }
    };

    let read_manifest = assembler.accepted_read_manifest();
    Ok(ImportDiscoveryResult {
        source_snapshot: close.snapshot,
        resolution: SourceResolutionInputs {
            root_path,
            root_display_path: root_source.to_owned(),
            context,
        },
        attempted_reads: attempted_reads_of(&read_manifest, &failed_reads),
        read_manifest,
        observed_absent_paths: close.observed_absent_paths,
        revision: close.closed,
        #[cfg(test)]
        input_revision: close.input_revision,
        #[cfg(test)]
        witness_discharge: close.witness_discharge,
        session: staging,
        assembler,
        std_root,
        configured_std_root,
        source_manifest,
        explicit_manifest_path: None,
        explicit_manifest_fingerprint: None,
        explicit_source_manifest_path: None,
        witness: close.witness,
    })
}

// Long-lived hosts begin each successor request by re-observing the exact
// accepted-read closure through this filesystem soundness boundary.
pub(crate) fn reload_from_filesystem(
    result: &mut ImportDiscoveryResult,
    supersession: Option<&dyn Fn() -> bool>,
) -> Result<(), SourceLoadError> {
    reload_from_filesystem_inner(result, supersession).map_err(prepare_source_load_error)
}

fn reload_from_filesystem_inner(
    result: &mut ImportDiscoveryResult,
    supersession: Option<&dyn Fn() -> bool>,
) -> Result<(), SourceLoadError> {
    let control = DiscoveryControl::superseding(supersession);
    // This attempt's observation record starts empty and is filled in once the
    // assembler exists, so a failure before any read is described as having
    // read nothing rather than inheriting the previous attempt's files.
    result.attempted_reads.clear();
    control.checkpoint()?;
    let source_manifest = match result.source_manifest.as_ref() {
        Some(previous) => match previous.reload() {
            Ok(manifest) => Some(manifest),
            Err(error) => {
                let mut failed_reads = FailedReads::new();
                push_failed_read(
                    &mut failed_reads,
                    previous.path.to_string_lossy().as_ref(),
                    error.clone(),
                    true,
                    false,
                );
                result.attempted_reads = failed_reads;
                return Err(SourceLoadError::Message(error));
            }
        },
        None => None,
    };
    control.checkpoint()?;
    if let Err(error) = validate_manifest_allows_source_with_display(
        source_manifest.as_ref(),
        result.resolution.root_path.to_string_lossy().as_ref(),
        &result.resolution.root_display_path,
        "root",
    ) {
        result.attempted_reads = source_manifest
            .as_ref()
            .map(|manifest| vec![manifest.attempted_read()])
            .unwrap_or_default();
        return Err(SourceLoadError::Message(error));
    }
    let policy_revision = source_manifest
        .as_ref()
        .map(SourceManifest::policy_revision)
        .unwrap_or_else(|| "unrestricted".into());
    let std_root = result.configured_std_root.as_deref().map(capture_std_root);
    let context = ImportDiscoveryContext::new(
        result.resolution.context.epoch(),
        result.resolution.context.project_root(),
        None,
        std_root
            .as_ref()
            .map(|root| root.to_string_lossy())
            .as_deref(),
        policy_revision.clone(),
    )
    .map_err(source_load_compiler_error)?;
    let mut failed_reads = FailedReads::new();
    let reobserved = match reobserve_accepted_reads(
        &result.source_snapshot,
        &result.read_manifest,
        source_manifest.as_ref(),
        &context,
        control,
        &mut failed_reads,
    ) {
        Ok(reobserved) => reobserved,
        Err(error) => {
            result.attempted_reads = attempted_reads_of(&result.read_manifest, &failed_reads);
            return Err(error);
        }
    };
    let root_module = result.source_snapshot.source_revision().root();
    let root_entry = result
        .read_manifest
        .iter()
        .find(|entry| entry.module() == root_module)
        .expect("a closed read manifest contains its root");
    let root = match reobserved.get(root_entry.requested_path()) {
        Some(root) => root,
        None => {
            result.attempted_reads = attempted_reads_of(&result.read_manifest, &failed_reads);
            return Err(SourceLoadError::Message(format!(
                "Error reading {}: source is no longer readable",
                root_entry.requested_path()
            )));
        }
    };
    // The retained root may have been retargeted since the previous close, so
    // its physical spelling is known only after reobservation. Recapture the
    // context with that spelling: discovery owns the overlap policy, and the
    // retargeted root passes it before the new assembler can classify or
    // publish the source.
    let context = ImportDiscoveryContext::new(
        context.epoch(),
        context.project_root(),
        Path::new(root.canonical_path())
            .parent()
            .map(|directory| directory.to_string_lossy())
            .as_deref(),
        context.std_root(),
        policy_revision,
    )
    .map_err(source_load_compiler_error)?;
    let mut assembler = DiscoverySourceAssembler::new_with_symlink_route(
        context.clone(),
        root.requested_path(),
        root.canonical_path(),
        root.metadata_identity(),
        root.metadata_fingerprint(),
        root.source().clone(),
        Arc::from(root.symlink_route().to_vec()),
    )
    .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
    // Seed only the root. Reobserved predecessor reads are an observation cache
    // for requests the new rooted frontier actually issues; making every old
    // read explicit would keep modules that are no longer reachable after an
    // import-set edit and grow the retained snapshot monotonically.
    let close = match drive_import_discovery_to_close(
        &mut assembler,
        &mut result.session,
        &context,
        source_manifest.as_ref(),
        Some(&reobserved),
        None,
        None,
        None,
        &mut failed_reads,
        control,
    ) {
        Err(SourceLoadError::Superseded) => {
            abort_import_input_request(&mut result.session).map_err(|errors| {
                SourceLoadError::Compiler {
                    snapshot: Some(result.source_snapshot.clone()),
                    errors: errors.into(),
                }
            })?;
            return Err(SourceLoadError::Superseded);
        }
        // A failed close commits nothing, so record what it managed to read
        // before it failed. Without this the watcher has no observation of the
        // module whose bytes made the attempt fail, and cannot tell the user's
        // next edit to it from a bare retry (RUE-2103). A superseded attempt is
        // excluded above: it was abandoned, not answered, and the restart
        // observes the newer bytes itself.
        Err(error) => {
            result.attempted_reads =
                attempted_reads_of(&assembler.accepted_read_manifest(), &failed_reads);
            return Err(error);
        }
        Ok(close) => close,
    };
    let read_manifest = assembler.accepted_read_manifest();
    result.attempted_reads = attempted_reads_of(&read_manifest, &failed_reads);
    result.source_snapshot = close.snapshot;
    result.read_manifest = read_manifest;
    result.observed_absent_paths = close.observed_absent_paths;
    result.revision = close.closed;
    result.assembler = assembler;
    result.witness = close.witness;
    result.resolution.context = context;
    result.std_root = std_root;
    result.source_manifest = source_manifest;
    #[cfg(test)]
    {
        result.input_revision = close.input_revision;
        #[cfg(test)]
        {
            result.witness_discharge = close.witness_discharge;
        }
    }
    // A successful close is an atomic commit boundary. Supersession observed
    // here reports that the watch cycle should restart, but the fully installed
    // host/session revision remains coherent and becomes the next cycle's
    // re-observation baseline; rolling only the assembler back would splice two
    // different committed revisions together.
    #[cfg(test)]
    fire_import_commit_hook();
    control.checkpoint()
}

/// Bounded rounds for reached-body trusted-toolchain acquisition. Each satisfied
/// round adds at least one demanded module and shrinks the outstanding demand
/// set, so the batched `Option`/`StrBuf` acquisition converges in one round; the
/// bound only guards against a compiler invariant violation that would spin.
const MAX_TOOLCHAIN_ACQUISITION_ROUNDS: usize = 4;

/// Drive reached-body trusted-toolchain acquisition to a fixed point on
/// `result`'s session (RUE-1112). Runs rooted, park-aware semantic analysis on
/// the committed closed revision: a reached body demanding an absent trusted std
/// module parks, the host satisfies exactly the parked demands under the B4
/// policy checks, publishes ONE strictly-additive successor in the same request
/// generation, and re-closes discovery on it before retrying.
///
/// Host filesystem access lives outside snapshot/query evaluation, so this loop
/// owns the physical reads and the assembler while the compiler only issues typed
/// demands and verifies each successor from records. A program with no reached
/// fallible intrinsic never parks and never reads std, so an unrelated program is
/// untouched even when std is malformed on disk. Returns `Ok(())` once semantic
/// analysis reaches a settled outcome — satisfied, or settled program
/// diagnostics that the driver's emit/compile surfaces report behind their own
/// preflight ordering. Only toolchain/hermetic acquisition failures surface
/// through [`SourceLoadError`].
pub(crate) fn acquire_reached_toolchain_modules(
    result: &mut ImportDiscoveryResult,
    options: &CompileOptions,
) -> Result<(), SourceLoadError> {
    acquire_reached_toolchain_modules_inner(result, options, DiscoveryControl::default())
        .map_err(prepare_source_load_error)
}

/// [`acquire_reached_toolchain_modules`] under a caller-owned cancellation
/// (RUE-1863, RUE-2174).
///
/// Acquisition blocks on demand reads, on a multi-wave trusted re-close, and
/// on the semantic probe that discovers each round's demands, so a watch cycle
/// or a service request needs the same prompt abandonment RUE-1830 gave
/// re-observation. Each round is a transaction: the demand reads land in a
/// CLONE of the assembler, and the host's committed state — snapshot, manifest,
/// revision, witness, assembler — is replaced only after the re-close returns.
/// The compiler may provisionally stage that successor while the re-close runs,
/// but a cancellation before close aborts the import-input request, restores
/// the session's committed selectors, and leaves every host field unchanged.
/// The semantic probe itself runs under the request's token, so a cancellation
/// during a long body-closure analysis stops there and settles nothing; it
/// reports [`SourceLoadError::Superseded`] like every other checkpoint.
///
/// A successful close is the commit boundary. The infallible host assignments
/// then run to completion, so a cancellation observed afterward keeps the new
/// session and host close coherent rather than rolling either half back.
pub(crate) fn acquire_reached_toolchain_modules_cancellable(
    result: &mut ImportDiscoveryResult,
    options: &CompileOptions,
    cancellation: &CompilationCancellation,
) -> Result<(), SourceLoadError> {
    acquire_reached_toolchain_modules_inner(
        result,
        options,
        DiscoveryControl::cancellable(cancellation),
    )
    .map_err(prepare_source_load_error)
}

/// Acquisition under a bare supersession probe, for the loader's own tests of
/// the round transaction: they trip the probe at counted checkpoints, which a
/// token cannot express. Production callers hold a request token and use
/// [`acquire_reached_toolchain_modules_cancellable`].
#[cfg(test)]
fn acquire_reached_toolchain_modules_superseding(
    result: &mut ImportDiscoveryResult,
    options: &CompileOptions,
    supersession: Option<&dyn Fn() -> bool>,
) -> Result<(), SourceLoadError> {
    acquire_reached_toolchain_modules_inner(
        result,
        options,
        DiscoveryControl::superseding(supersession),
    )
    .map_err(prepare_source_load_error)
}

fn acquire_reached_toolchain_modules_inner(
    result: &mut ImportDiscoveryResult,
    options: &CompileOptions,
    control: DiscoveryControl<'_>,
) -> Result<(), SourceLoadError> {
    // A discovery that did not close valid (missing or ambiguous imports) has no
    // queryable program, so semantic analysis cannot run and there is nothing to
    // acquire. Leave it untouched: the driver surfaces the canonical import
    // diagnostics through its closed-revision check, exactly as before this loop
    // existed. Running semantic here would preempt that with an opaque
    // "no successful parsed program" error.
    if result.revision.status() != ImportDiscoveryStatus::ClosedValid {
        return Ok(());
    }
    for _ in 0..MAX_TOOLCHAIN_ACQUISITION_ROUNDS {
        control.checkpoint()?;
        match rooted_or_toolchain_park_with_cancellation(
            &mut result.session,
            options,
            &control.probe_cancellation(),
        ) {
            // Analysis satisfied every reached-body demand (or there were none).
            RootedParkOutcome::Ready => return Ok(()),
            // The request was abandoned inside the probe. Nothing was settled
            // or attached, so this is the same report every other checkpoint
            // makes; it is never a program diagnostic.
            RootedParkOutcome::Canceled => return Err(SourceLoadError::Superseded),
            // Deterministic program diagnostics — the source itself, not the
            // toolchain, is at fault, and an erroneous body raises no toolchain
            // park, so there is nothing here to acquire. Reporting stays with
            // the driver's emit/compile surfaces, which run their own preflight
            // checks (e.g. the output-alias guard) ahead of semantic
            // diagnostics; surfacing the errors from this loop would invert
            // that ordering. The semantic attempt is memoized, so the later
            // surface re-reads the cached outcome rather than re-analyzing.
            RootedParkOutcome::Errors(_) => return Ok(()),
            // A reached body demands trusted std modules absent from the current
            // revision. Satisfy exactly the parked demands, publish one successor,
            // and re-close so semantic can retry on it.
            RootedParkOutcome::Parked(park) => {
                if result.explicit_manifest_path.is_some() {
                    return Err(SourceLoadError::Message(
                        "Error: explicit module manifest is incomplete for reached toolchain support; regenerate it with the required standard-library entries"
                            .into(),
                    ));
                }
                // Attribute only the host work which satisfies the park. The
                // semantic request above already owns its own phase spans; wrapping
                // the whole fixed-point loop here would misreport that cached
                // semantic work as toolchain acquisition.
                let _span = tracing::info_span!("toolchain_acquisition").entered();
                // Demand reads land in a clone so a superseded round leaves the
                // committed assembler exactly as the last successful close left
                // it, rather than carrying a partial module set forward
                // (RUE-1863).
                let mut round_assembler = result.assembler.clone();
                let mut failed_reads = FailedReads::new();
                for demand in park.demands() {
                    control.checkpoint()?;
                    // A demanded toolchain module is read outside the import
                    // frontier, so its rejections are recorded here rather than
                    // in `execute_import_request`. Without it a std module that
                    // is present but unreadable reports once and then goes
                    // silent over every later save, exactly as a program module
                    // did (RUE-2105).
                    if let Err(error) = satisfy_toolchain_module_demand(
                        &mut round_assembler,
                        &result.resolution.context,
                        result.std_root.as_deref(),
                        result.source_manifest.as_ref(),
                        demand,
                    ) {
                        record_failed_toolchain_demand(
                            &mut failed_reads,
                            &toolchain_module_path(&result.resolution.context, demand),
                            &error,
                        );
                        result.attempted_reads = attempted_reads_of(
                            &round_assembler.accepted_read_manifest(),
                            &failed_reads,
                        );
                        return Err(SourceLoadError::from(error));
                    }
                }
                let successor = round_assembler
                    .snapshot()
                    .map_err(|error| SourceLoadError::Message(format!("Error: {error}")))?;
                let reads = round_assembler.accepted_read_manifest();
                // The park just attached its exact demanded set to the closed
                // continuation, so an authorizing token must be outstanding.
                let token = closed_discovery_continuation(&result.session).ok_or_else(|| {
                    source_load_internal_error(
                        Some(result.source_snapshot.clone()),
                        "a reached-body toolchain park issued no authorizing continuation",
                    )
                })?;
                let delta = publish_trusted_toolchain_successor(
                    &mut result.session,
                    token,
                    &result.witness,
                    &successor,
                    reads,
                )
                .map_err(|errors| SourceLoadError::Compiler {
                    snapshot: Some(successor.clone()),
                    errors,
                })?;
                // Same-generation re-close on the successor. Its module delta is
                // derived and verified from the opaque `delta` capability by the
                // compiler — the host cannot choose or omit it. The appended
                // leaves' `@import` edges (e.g. strbuf → option/arraybuf/rawbuf)
                // are discovered and read here; the predecessor graph is carried
                // closed and never re-rooted. A malformed or missing transitive
                // trusted leaf fails during this re-close, and classification
                // (below) attributes it to the actual failing module.
                let reclosed = match drive_import_discovery_to_close(
                    &mut round_assembler,
                    &mut result.session,
                    &result.resolution.context,
                    result.source_manifest.as_ref(),
                    None,
                    None,
                    Some(delta.revision()),
                    Some(ReClose { delta: &delta }),
                    &mut failed_reads,
                    control,
                ) {
                    Ok(reclosed) => reclosed,
                    Err(error) => {
                        // Same as the re-observation failure above: the round
                        // commits nothing, so its reads survive only here, and
                        // the watcher needs them to tell a newly broken
                        // toolchain module from the same one on the next retry
                        // (RUE-2103).
                        if !matches!(error, SourceLoadError::Superseded) {
                            result.attempted_reads = attempted_reads_of(
                                &round_assembler.accepted_read_manifest(),
                                &failed_reads,
                            );
                        }
                        let error = reclassify_reclose_failure(
                            error,
                            &result.resolution.context,
                            park.demands(),
                        );
                        abort_import_input_request(&mut result.session).map_err(|errors| {
                            SourceLoadError::Compiler {
                                snapshot: Some(result.source_snapshot.clone()),
                                errors: errors.into(),
                            }
                        })?;
                        return Err(error);
                    }
                };
                // Commit boundary: every assignment below is infallible, so the
                // round is applied whole or not at all.
                result.read_manifest = round_assembler.accepted_read_manifest();
                result.attempted_reads = attempted_reads_of(&result.read_manifest, &failed_reads);
                result.assembler = round_assembler;
                result.source_snapshot = reclosed.snapshot;
                result.revision = reclosed.closed;
                result.observed_absent_paths = reclosed.observed_absent_paths;
                result.witness = reclosed.witness;
                #[cfg(test)]
                {
                    result.input_revision = reclosed.input_revision;
                    result.witness_discharge = reclosed.witness_discharge;
                }
            }
        }
    }
    // Still parking after the bound: acquisition is not converging even though
    // every round published a successor. This violates the host/compiler
    // continuation contract, so preserve it as a graceful ICE rather than
    // misclassifying it as toolchain integrity or spinning forever.
    Err(source_load_internal_error(
        Some(result.source_snapshot.clone()),
        "reached-body trusted-toolchain acquisition did not converge after publishing successors",
    ))
}

/// Attribute a non-accepted observation for a toolchain-internal `@import` edge
/// (a transitive trusted leaf reached during the re-close) to the exact failing
/// module. A policy/containment denial is a hermetic build-configuration failure;
/// an absent, unreadable, or invalid-type module is a broken-installation
/// (toolchain-integrity) failure. An accepted observation returns `None`.
fn classify_trusted_transitive_failure(
    context: &ImportDiscoveryContext,
    observations: &[ImportObservation],
) -> Option<SourceLoadError> {
    for observation in observations {
        let requested = observation.request().requested_path().to_owned();
        // The compiler owns requested-path → trusted-namespace classification;
        // a path outside the captured std root is named as itself.
        let logical = trusted_logical_path_for_requested(context, &requested)
            .unwrap_or_else(|| requested.clone());
        let path = PathBuf::from(&requested);
        let error = match observation.status() {
            ImportObservationStatus::PresentReadable { .. } => continue,
            ImportObservationStatus::Absent => {
                SourceLoadError::Toolchain(ToolchainIntegrityError::Missing {
                    logical_path: logical,
                    path,
                })
            }
            ImportObservationStatus::InvalidPhysicalType { .. } => {
                SourceLoadError::Toolchain(ToolchainIntegrityError::Missing {
                    logical_path: logical,
                    path,
                })
            }
            ImportObservationStatus::PresentUnreadable(reason) => {
                SourceLoadError::Toolchain(ToolchainIntegrityError::Unreadable {
                    logical_path: logical,
                    path,
                    reason: reason.to_string(),
                })
            }
            ImportObservationStatus::UnstableRead(reason) => {
                SourceLoadError::Toolchain(ToolchainIntegrityError::Unreadable {
                    logical_path: logical,
                    path,
                    reason: reason.to_string(),
                })
            }
            ImportObservationStatus::DeniedLexical => {
                SourceLoadError::HermeticDenial(HermeticDenialError {
                    logical_path: logical,
                    path,
                    reason: "the source manifest does not declare this path".to_owned(),
                    route_only: false,
                })
            }
            ImportObservationStatus::DeniedCanonical { canonical_path } => {
                SourceLoadError::HermeticDenial(HermeticDenialError {
                    logical_path: logical,
                    path: PathBuf::from(canonical_path.as_ref()),
                    reason: "its canonical path is not listed in the source manifest".to_owned(),
                    route_only: true,
                })
            }
            ImportObservationStatus::Cancelled => continue,
        };
        return Some(error);
    }
    None
}

/// Classify a compiler failure from a trusted-toolchain re-close. The re-close's
/// only new modules are trusted std leaves (the appended leaves plus the
/// transitive helpers they import), so a parse/close compiler failure is a
/// malformed toolchain module — a broken installation, not a program error. The
/// failure is attributed to the module the diagnostics point at (via the error
/// span's file), so a malformed transitive leaf such as `arraybuf.rue` is named
/// as itself rather than the root demand. Denial, absence, and unreadable
/// transitive leaves are already classified from their observation earlier in the
/// re-close; only a malformed (read-but-unparseable) leaf reaches here.
/// Infrastructure failures (`Message`) and already-typed toolchain/hermetic
/// errors pass through unchanged.
fn reclassify_reclose_failure(
    error: SourceLoadError,
    context: &ImportDiscoveryContext,
    demands: &[TrustedToolchainModuleDemand],
) -> SourceLoadError {
    match error {
        SourceLoadError::Compiler { snapshot, errors } => {
            // Attribute to the module the diagnostics locate, if any.
            let failing = snapshot.as_ref().and_then(|snapshot| {
                errors
                    .iter()
                    .find_map(|error| error.span())
                    .and_then(|span| {
                        let module = snapshot.module_id(span.file_id)?;
                        let path = snapshot
                            .metadata()
                            .physical_path(span.file_id)
                            .map(PathBuf::from)
                            .unwrap_or_default();
                        Some((module.as_str().to_owned(), path))
                    })
            });
            let (logical_path, path) = failing.unwrap_or_else(|| {
                // No locatable span: fall back to the first parked demand.
                let demand = demands.first();
                (
                    demand
                        .map(|demand| demand.logical_path().to_owned())
                        .unwrap_or_default(),
                    demand
                        .map(|demand| toolchain_module_path(context, demand))
                        .unwrap_or_default(),
                )
            });
            SourceLoadError::Toolchain(ToolchainIntegrityError::Malformed {
                logical_path,
                path,
                errors,
            })
        }
        other => other,
    }
}

/// A deterministic toolchain-integrity failure raised by the host while
/// satisfying a [`TrustedToolchainModuleDemand`].
///
/// The standard library exists as a toolchain guarantee: a missing, unreadable,
/// or malformed `option.rue` at the host read is a broken installation, like a
/// missing linker — a loud, typed, environmental failure, not a language-semantics
/// state. It is raised only for a program whose reached bodies actually demand the
/// module; programs that never demand it never observe it. It is folded into
/// [`SourceLoadError::Toolchain`] and kept distinct from a hermetic policy denial.
#[derive(Debug)]
pub enum ToolchainIntegrityError {
    /// A trusted toolchain module was demanded but no standard-library root is
    /// configured, so the host cannot resolve it at all.
    StdRootUnavailable { logical_path: String },
    /// The trusted module does not exist under the configured std root.
    Missing { logical_path: String, path: PathBuf },
    /// The trusted module exists but could not be read stably.
    Unreadable {
        logical_path: String,
        path: PathBuf,
        reason: String,
    },
    /// The trusted module was read but does not form a well-formed module.
    Malformed {
        logical_path: String,
        path: PathBuf,
        errors: CompileErrors,
    },
    /// The host published the successor but the demanded trusted module did not
    /// appear in it — an internal contradiction. Production acquisition routes
    /// this condition through the graceful E9000 ICE path rather than treating
    /// it as a toolchain-integrity failure.
    UnsatisfiedAfterPublish { logical_path: String },
}

impl std::fmt::Display for ToolchainIntegrityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Toolchain integrity error: ")?;
        // The synthetic logical identity keys the module inside the compiler;
        // a person is told the name a program spells (`std.option`), through
        // the one display policy every diagnostic uses (RUE-2164, RUE-2192).
        // The filesystem path beside it stays as observed: it names the read
        // that failed.
        match self {
            Self::StdRootUnavailable { logical_path } => write!(
                f,
                "the program requires the trusted standard-library module '{}', but no standard-library path is configured (set RUE_STD_PATH). This is a broken toolchain installation, not a program error.",
                module_display_name(logical_path)
            ),
            Self::Missing { logical_path, path } => write!(
                f,
                "the trusted standard-library module '{}' is missing from the toolchain at '{}'. The standard library must exist as a toolchain guarantee; this is a broken installation.",
                module_display_name(logical_path),
                path.display()
            ),
            Self::Unreadable {
                logical_path,
                path,
                reason,
            } => write!(
                f,
                "the trusted standard-library module '{}' at '{}' could not be read: {reason}. This is a broken toolchain installation.",
                module_display_name(logical_path),
                path.display()
            ),
            Self::Malformed {
                logical_path,
                path,
                errors,
            } => write!(
                f,
                "the trusted standard-library module '{}' at '{}' is malformed: {errors}. This is a broken toolchain installation.",
                module_display_name(logical_path),
                path.display()
            ),
            Self::UnsatisfiedAfterPublish { logical_path } => write!(
                f,
                "the trusted standard-library module '{}' was read and published but did not appear in the successor module set. This is a compiler invariant violation.",
                module_display_name(logical_path)
            ),
        }
    }
}

/// A hermetic build-configuration denial while satisfying a
/// [`TrustedToolchainModuleDemand`] (RUE-1112).
///
/// A trusted-module path the hermetic build configuration forbids — the
/// `--source-manifest` policy did not authorize the read, or the module
/// canonicalizes outside the standard-library root (a symlink escape). This is
/// deterministically DISTINCT from a missing or broken toolchain: the
/// installation may be intact, but the sandbox policy denies the read, so the
/// remedy is the source manifest, not the toolchain. It therefore carries its
/// own outer classification and presentation and never the "toolchain integrity"
/// / broken-installation framing. A manifest denial is enforced before any
/// filesystem probe, so a lexically denied path is never even stat-ed.
/// Canonical denials retain route observation authority without content reads.
#[derive(Debug)]
pub struct HermeticDenialError {
    pub(crate) logical_path: String,
    pub(crate) path: PathBuf,
    pub(crate) reason: String,
    pub(crate) route_only: bool,
}

impl std::fmt::Display for HermeticDenialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Hermetic build configuration error: the trusted standard-library module '{}' at '{}' is not permitted by the hermetic build configuration: {}. This is a build-configuration error (adjust the source manifest), not a broken toolchain.",
            module_display_name(&self.logical_path),
            self.path.display(),
            self.reason
        )
    }
}

/// The outcome of a failed trusted-toolchain-module acquisition: either the
/// toolchain itself is broken ([`ToolchainIntegrityError`]) or the hermetic build
/// configuration denies the read ([`HermeticDenialError`]). These two classes are
/// kept distinct all the way to the CLI so a denied read is never presented as a
/// corrupt toolchain.
#[derive(Debug)]
pub(crate) enum ToolchainAcquisitionError {
    Toolchain(ToolchainIntegrityError),
    Hermetic(HermeticDenialError),
}

impl std::fmt::Display for ToolchainAcquisitionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Toolchain(error) => write!(f, "{error}"),
            Self::Hermetic(error) => write!(f, "{error}"),
        }
    }
}

impl From<ToolchainIntegrityError> for ToolchainAcquisitionError {
    fn from(error: ToolchainIntegrityError) -> Self {
        Self::Toolchain(error)
    }
}

impl From<HermeticDenialError> for ToolchainAcquisitionError {
    fn from(error: HermeticDenialError) -> Self {
        Self::Hermetic(error)
    }
}

impl From<ToolchainAcquisitionError> for SourceLoadError {
    fn from(error: ToolchainAcquisitionError) -> Self {
        match error {
            ToolchainAcquisitionError::Toolchain(error) => SourceLoadError::Toolchain(error),
            ToolchainAcquisitionError::Hermetic(error) => SourceLoadError::HermeticDenial(error),
        }
    }
}

/// Resolve one trusted module against the std root, read it under the same
/// stability contract as ordinary imports, and add it to the assembler through
/// the trusted classification. This never touches the import ledger.
///
/// A trusted-module read obeys the same manifest policy as an ordinary import
/// read: the manifest is the authority, consulted *before* any filesystem
/// probe. The lexical declaration check runs first so a denied path is never
/// even stat-ed; the resolved module must then canonicalize under the std root
/// (a symlink that escapes it is rejected) and satisfy the manifest's canonical
/// allow-list. A policy denial is a hermetic build-configuration failure,
/// deterministically distinct from a missing or malformed toolchain.
fn satisfy_toolchain_module_demand(
    assembler: &mut DiscoverySourceAssembler,
    context: &ImportDiscoveryContext,
    std_root: Option<&Path>,
    source_manifest: Option<&SourceManifest>,
    demand: &TrustedToolchainModuleDemand,
) -> Result<(), ToolchainAcquisitionError> {
    let std_root_unavailable = || ToolchainIntegrityError::StdRootUnavailable {
        logical_path: demand.logical_path().to_owned(),
    };
    let std_root = std_root.ok_or_else(std_root_unavailable)?;
    // Discovery owns "trusted module -> requested spelling". Deriving it here
    // instead would be a second answer to that question, free to disagree with
    // the identity the compiler mints for the module it publishes.
    let module = demand
        .trusted_module_id()
        .map_err(|_| std_root_unavailable())?;
    let requested = PathBuf::from(
        requested_path_for_module(context, &module).map_err(|_| std_root_unavailable())?,
    );

    // Manifest authority before any probe. A path the policy does not lexically
    // declare must not touch the filesystem at all, so this check precedes
    // `canonicalize`.
    if let Some(manifest) = source_manifest
        && !manifest.declares_path_without_probe(&requested)
    {
        return Err(HermeticDenialError {
            logical_path: demand.logical_path().to_owned(),
            path: requested,
            reason: format!(
                "the source manifest '{}' does not declare this path",
                manifest.display_path()
            ),
            route_only: false,
        }
        .into());
    }

    let canonical = match fs::canonicalize(&requested) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ToolchainIntegrityError::Missing {
                logical_path: demand.logical_path().to_owned(),
                path: requested,
            }
            .into());
        }
        Err(error) => {
            return Err(ToolchainIntegrityError::Unreadable {
                logical_path: demand.logical_path().to_owned(),
                path: requested,
                reason: error.to_string(),
            }
            .into());
        }
    };
    if !canonical.is_file() {
        return Err(ToolchainIntegrityError::Missing {
            logical_path: demand.logical_path().to_owned(),
            path: requested,
        }
        .into());
    }

    // Canonical containment: the resolved module must lie under the canonical
    // std root. Trusted classification grants standard-library provenance, so a
    // symlink that escapes the std root (pointing at an arbitrary file) can never
    // be admitted as trusted — that would let a hostile layout inject a "trusted"
    // module from outside the toolchain.
    let canonical_std_root = fs::canonicalize(std_root).map_err(|error| HermeticDenialError {
        logical_path: demand.logical_path().to_owned(),
        path: requested.clone(),
        reason: format!(
            "the standard-library root '{}' cannot be canonicalized: {error}",
            std_root.display()
        ),
        route_only: true,
    })?;
    if !canonical.starts_with(&canonical_std_root) {
        return Err(HermeticDenialError {
            logical_path: demand.logical_path().to_owned(),
            path: canonical,
            reason: format!(
                "it canonicalizes outside the standard-library root '{}'",
                canonical_std_root.display()
            ),
            route_only: true,
        }
        .into());
    }

    // Canonical manifest allow-list: after canonicalization the module must still
    // be an allowed read, matching the ordinary import policy's canonical arm.
    if let Some(manifest) = source_manifest
        && !manifest.allows_canonical(&canonical)
    {
        return Err(HermeticDenialError {
            logical_path: demand.logical_path().to_owned(),
            path: canonical,
            reason: format!(
                "its canonical path is not listed in the source manifest '{}'",
                manifest.display_path()
            ),
            route_only: true,
        }
        .into());
    }

    let read = stable_read_to_string(&canonical).map_err(|error| match error {
        StableReadError::Io(error) => ToolchainIntegrityError::Unreadable {
            logical_path: demand.logical_path().to_owned(),
            path: requested.clone(),
            reason: error.to_string(),
        },
        StableReadError::Changed => ToolchainIntegrityError::Unreadable {
            logical_path: demand.logical_path().to_owned(),
            path: requested.clone(),
            reason: "module metadata changed during read".to_owned(),
        },
    })?;

    assembler
        .add_explicit_with_symlink_route(
            requested.to_string_lossy().as_ref(),
            canonical.to_string_lossy().as_ref(),
            read.identity,
            read.fingerprint,
            Arc::new(read.source),
            symlink_route(&requested, std_root),
        )
        .map_err(|error| ToolchainIntegrityError::Unreadable {
            logical_path: demand.logical_path().to_owned(),
            path: requested,
            reason: format!("trusted classification rejected the module: {error}"),
        })?;
    Ok(())
}

/// The path a trusted toolchain module would have been read from, for a
/// diagnostic that must name one. Discovery answers it; a context with no
/// captured std root has no filesystem spelling to give, so the module is named
/// by its logical path.
fn toolchain_module_path(
    context: &ImportDiscoveryContext,
    demand: &TrustedToolchainModuleDemand,
) -> PathBuf {
    demand
        .trusted_module_id()
        .and_then(|module| requested_path_for_module(context, &module))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(demand.logical_path()))
}

#[cfg(test)]
mod architecture_tests {
    const IMPORT_DISCOVERY_AUTHORITIES: &[&str] = &[
        "stage_import_discovery",
        "close_import_discovery",
        "AcceptedImportSource::new",
        "ImportObservation::accepted",
        "ImportObservationLedger",
        "DiscoverySourceAssembler::new",
    ];

    fn production_before_tests(source: &str) -> &str {
        source
            .split("\n#[cfg(test)]\nmod ")
            .next()
            .unwrap_or(source)
    }

    fn forbidden_import_discovery_authority(source: &str) -> Option<&'static str> {
        let production = production_before_tests(source);
        IMPORT_DISCOVERY_AUTHORITIES
            .iter()
            .copied()
            .find(|authority| production.contains(authority))
    }

    #[test]
    fn source_loader_remains_the_only_cli_import_discovery_authority() {
        for (name, source) in [
            ("main.rs", include_str!("main.rs")),
            ("compile.rs", include_str!("compile.rs")),
            ("emit.rs", include_str!("emit.rs")),
            ("output.rs", include_str!("output.rs")),
        ] {
            if let Some(authority) = forbidden_import_discovery_authority(source) {
                panic!("{name} must delegate {authority} to source_loader.rs");
            }
        }
    }

    #[test]
    fn cli_executes_only_revision_pinned_compiler_frontiers() {
        let production = production_before_tests(include_str!("source_loader.rs"));
        assert!(!production.contains(".pending_requests("));
        for required_boundary in [
            "begin_import_input_request(",
            "import_demand_frontier_for_roots(",
            "publish_import_observation_batch(",
        ] {
            assert_eq!(
                production.matches(required_boundary).count(),
                1,
                "host boundary must have exactly one call: {required_boundary}"
            );
        }
    }

    #[test]
    fn accepted_read_module_sources_use_the_snapshot_projection() {
        let production = production_before_tests(include_str!("source_loader.rs"));
        let compact: String = production.split_whitespace().collect();
        assert_eq!(
            compact
                .matches("shared_source_for_module(entry.module())")
                .count(),
            2,
            "reobservation and watch-input construction must use the canonical projection"
        );
        assert!(!compact.contains("snapshot.files().find_map"));
        assert!(!compact.contains("source_snapshot.files().find"));
    }

    #[test]
    fn authority_scan_looks_past_test_gated_imports_but_not_into_test_modules() {
        let peer = r#"
#[cfg(test)]
use crate::test_support;

fn duplicate_peer() {
    stage_import_discovery();
}

#[cfg(test)]
mod tests {
    fn test_only_reference() {
        close_import_discovery();
    }
}
"#;

        assert_eq!(
            forbidden_import_discovery_authority(peer),
            Some("stage_import_discovery")
        );
        assert!(!production_before_tests(peer).contains("close_import_discovery"));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(name: &str) -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path =
                std::env::temp_dir().join(format!("rue-{name}-{}-{unique}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn write(&self, relative: &str, source: &str) -> PathBuf {
            let path = self.path.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, source).unwrap();
            path
        }
    }

    fn exact_snapshot_projection(
        snapshot: &SourceSnapshot,
    ) -> Vec<(u32, String, String, String, String, String)> {
        snapshot
            .files()
            .map(|source| {
                (
                    source.file_id.index(),
                    source.path.to_owned(),
                    source.source.to_owned(),
                    snapshot
                        .module_id(source.file_id)
                        .expect("snapshot file has a module identity")
                        .as_str()
                        .to_owned(),
                    format!(
                        "{:?}",
                        snapshot
                            .source_id(source.file_id)
                            .expect("snapshot file has a source identity")
                    ),
                    snapshot
                        .metadata()
                        .logical_path(source.file_id)
                        .expect("snapshot file has a logical path")
                        .to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn source_manifest_entry_parses_comments_and_escaped_hashes() {
        assert_eq!(
            parse_source_manifest_entry("main.rue # comment"),
            "main.rue"
        );
        assert_eq!(
            parse_source_manifest_entry("dir/has\\#hash.rue # comment"),
            "dir/has#hash.rue"
        );
        assert_eq!(
            parse_source_manifest_entry("dir/has\\\\#comment.rue"),
            "dir/has\\\\"
        );
        assert_eq!(
            parse_source_manifest_entry("dir/trailing-backslash\\"),
            "dir/trailing-backslash\\"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_routes_are_boundary_scoped_and_pair_distinguishing() {
        let dir = TestDir::new("symlink-evidence-boundary");
        let actual_project = dir.path.join("actual").join("project");
        fs::create_dir_all(&actual_project).unwrap();
        fs::write(actual_project.join("real.rue"), "source").unwrap();
        let shared = dir.path.join("shared");
        std::os::unix::fs::symlink(dir.path.join("actual"), &shared).unwrap();
        let boundary = shared.join("project");

        // The shared prefix is outside the captured project boundary. Direct
        // spellings, including a case-only alias on a case-insensitive host,
        // must not inherit symlink evidence from that ancestor.
        assert!(symlink_route(&boundary.join("real.rue"), &boundary).is_empty());
        assert!(symlink_route(&boundary.join("REAL.rue"), &boundary).is_empty());

        // A symlink introduced below the boundary remains spelling-specific.
        let leaf = boundary.join("alias.rue");
        std::os::unix::fs::symlink("real.rue", &leaf).unwrap();
        let leaf_route = symlink_route(&leaf, &boundary);
        assert_eq!(leaf_route.len(), 1);
        assert_ne!(leaf_route.as_ref(), &[]);

        // Direct and leaf-alias routes differ, so they are aliases that can
        // safely deduplicate. Two distinct leaf aliases also have distinct
        // route identities even when they target the same canonical file.
        let leaf_two = boundary.join("alias-two.rue");
        std::os::unix::fs::symlink("real.rue", &leaf_two).unwrap();
        let leaf_two_route = symlink_route(&leaf_two, &boundary);
        assert_ne!(leaf_route.as_ref(), leaf_two_route.as_ref());

        // A directory symlink below the captured boundary is part of both
        // spellings' route. This is the case-only alias shape on a
        // case-insensitive filesystem: both routes are identical and must be
        // diagnosed rather than treated as distinct symlink aliases.
        let below_boundary = dir.path.join("below");
        fs::create_dir_all(below_boundary.join("project")).unwrap();
        fs::write(below_boundary.join("project").join("real.rue"), "source").unwrap();
        let project_alias = below_boundary.join("project-alias");
        std::os::unix::fs::symlink(below_boundary.join("project"), &project_alias).unwrap();
        let lower = project_alias.join("real.rue");
        let upper = project_alias.join("REAL.rue");
        let lower_route = symlink_route(&lower, &below_boundary);
        let upper_route = symlink_route(&upper, &below_boundary);
        assert_eq!(lower_route, upper_route);
        assert_eq!(lower_route.len(), 1);
    }

    #[test]
    fn source_manifest_load_allows_escaped_hash_in_path() {
        let dir = TestDir::new("source-manifest-escaped-hash");
        let main = dir.write("main.rue", "fn main() -> i32 { 0 }\n");
        let hashed = dir.write("has#hash.rue", "pub fn answer() -> i32 { 42 }\n");
        let manifest = dir.write(
            "sources.manifest",
            "main.rue # normal comment\nhas\\#hash.rue # comment after escaped path\n",
        );

        let manifest = SourceManifest::load(manifest.to_str().unwrap()).unwrap();

        assert!(manifest.allows_canonical(&fs::canonicalize(main).unwrap()));
        assert!(manifest.allows_canonical(&fs::canonicalize(hashed).unwrap()));
    }

    #[test]
    fn failed_initial_manifest_load_retains_its_loader_observation() {
        let dir = TestDir::new("source-manifest-failed-observation");
        dir.write("main.rue", "fn main() -> i32 { 0 }\n");
        let manifest_path = dir.path.join("sources.manifest");
        let context = HostPathContext::from_working_directory(dir.path.clone()).unwrap();
        let root = dir.path.join("main.rue");
        let root = root.to_string_lossy().into_owned();
        let manifest = manifest_path.to_string_lossy().into_owned();

        let failure = load_with_observations(SourceLoadRequest {
            root_source: &root,
            source_manifest_path: Some(&manifest),
            std_root: None,
            compiler_config: CompilerSessionConfig::default(),
            path_context: &context,
        })
        .expect_err("the missing manifest must reject the initial load");
        let SourceLoadError::Message(error) = failure.error else {
            panic!("missing manifest should be a source-load message");
        };
        assert!(error.contains("source manifest"));
        assert_eq!(failure.attempted_reads.len(), 1);
        assert_eq!(
            failure.attempted_reads[0].requested_path,
            Arc::<str>::from(manifest_path.to_string_lossy().into_owned())
        );
        assert!(!failure.attempted_reads[0].changed());

        fs::write(&manifest_path, "main.rue\n").unwrap();
        assert!(failure.attempted_reads[0].changed());
    }

    #[test]
    fn unreadable_import_candidate_is_an_error_not_absence() {
        let dir = TestDir::new("unreadable-import");
        let main_path = dir.write(
            "main.rue",
            "const h = @import(\"helper.rue\");\nfn main() -> i32 { 0 }\n",
        );
        fs::write(dir.path.join("helper.rue"), [0xFFu8]).unwrap();

        let root_source = main_path.to_string_lossy().into_owned();
        assert!(discover_and_load_imports(&root_source, None, None).is_err());

        fs::write(dir.path.join("helper.rue"), "pub fn h() -> i32 { 1 }\n").unwrap();
        let result = discover_and_load_imports(&root_source, None, None).unwrap();
        assert_eq!(result.source_snapshot.len(), 2);
    }

    #[test]
    fn wide_same_depth_imports_use_one_host_frontier_round() {
        let single = TestDir::new("single-frontier");
        let single_main = single.write(
            "main.rue",
            r#"const a = @import("a.rue"); fn main() -> i32 { 0 }"#,
        );
        single.write("a.rue", "pub fn value() -> i32 { 1 }");
        let single_result =
            discover_and_load_imports(single_main.to_str().unwrap(), None, None).unwrap();

        let wide = TestDir::new("wide-frontier");
        let mut source = String::new();
        for index in 0..24 {
            source.push_str(&format!("const m{index} = @import(\"m{index}.rue\");\n"));
            wide.write(
                &format!("m{index}.rue"),
                &format!("pub fn value{index}() -> i32 {{ {index} }}"),
            );
        }
        source.push_str("fn main() -> i32 { 0 }\n");
        let wide_main = wide.write("main.rue", &source);
        let wide_result =
            discover_and_load_imports(wide_main.to_str().unwrap(), None, None).unwrap();

        assert_eq!(single_result.input_revision.frontier_round(), 1);
        assert_eq!(
            wide_result.input_revision.frontier_round(),
            single_result.input_revision.frontier_round(),
            "frontier count must depend on graph depth, not same-depth width"
        );
        assert_eq!(wide_result.read_manifest.len(), 25);
    }

    /// ADR-0075: depth costs hops inside one wave, not published revisions. This
    /// chain is three imports deep and still publishes exactly one discovery
    /// revision — the wave reads `a`, resolves ITS import in the same round,
    /// reads `b`, and so on to the fixed point before publishing once.
    #[test]
    fn import_chain_publishes_one_revision_per_wave_regardless_of_depth() {
        let dir = TestDir::new("depth-frontier");
        let main = dir.write(
            "main.rue",
            r#"const a = @import("a.rue"); fn main() -> i32 { a.b.c.value() }"#,
        );
        dir.write(
            "a.rue",
            r#"pub const b = @import("b.rue"); pub fn a() -> i32 { 1 }"#,
        );
        dir.write(
            "b.rue",
            r#"pub const c = @import("c.rue"); pub fn b() -> i32 { 2 }"#,
        );
        dir.write("c.rue", "pub fn value() -> i32 { 3 }");

        let result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        assert_eq!(result.input_revision.frontier_round(), 1);
        assert_eq!(result.read_manifest.len(), 4);
    }

    /// ADR-0075 witness soundness. The cumulative record is what lets an
    /// ordinary discovery skip the closing whole-plan rooting, so the fallback
    /// it replaces has to stay reachable and correct. Forge a record that
    /// cannot prove coverage and the whole-plan rooting must fire, producing
    /// the same close.
    #[test]
    fn a_record_that_cannot_prove_coverage_falls_back_to_the_whole_plan_rooting() {
        const MODULES: usize = 8;
        let dir = TestDir::new("witness-fallback");
        let main = dir.write(
            "main.rue",
            r#"const next = @import("m1.rue"); fn main() -> i32 { 0 }"#,
        );
        for index in 1..MODULES {
            let source = if index + 1 == MODULES {
                format!("pub fn value{index}() -> i32 {{ {index} }}")
            } else {
                format!(
                    "pub const next = @import(\"m{}.rue\"); pub fn value{index}() -> i32 {{ {index} }}",
                    index + 1
                )
            };
            dir.write(&format!("m{index}.rue"), &source);
        }
        let root = main.to_str().unwrap();

        let proven = discover_and_load_imports(root, None, None).unwrap();
        assert_eq!(
            proven.witness_discharge,
            WitnessDischarge {
                cumulative: 1,
                reroot: 0
            }
        );

        let forged = {
            let _armed = ForgedUncoveredSegment::arm();
            discover_and_load_imports(root, None, None).unwrap()
        };
        assert_eq!(
            forged.witness_discharge,
            WitnessDischarge {
                cumulative: 0,
                reroot: 1
            },
            "a record that cannot prove coverage must re-root the whole plan"
        );

        // The fallback is a proof strategy, not a different answer: same reads,
        // same closed plan, same revision count.
        assert_eq!(forged.read_manifest, proven.read_manifest);
        assert_eq!(
            forged.input_revision.frontier_round(),
            proven.input_revision.frontier_round()
        );
        // And it costs exactly what it used to: one extra rooting per plan
        // occurrence, which is the dispatch the cumulative record removes.
        assert_eq!(
            import_frontier_roots_requested(&forged.session),
            import_frontier_roots_requested(&proven.session) + (MODULES as u64 - 1),
            "the fallback re-dispatches the whole plan the record would have proven"
        );
    }

    #[test]
    fn import_chain_stages_only_each_new_module_and_import_group() {
        const MODULES: usize = 32;
        let dir = TestDir::new("linear-depth-staging");
        let main = dir.write(
            "main.rue",
            r#"const next = @import("m1.rue"); fn main() -> i32 { 0 }"#,
        );
        for index in 1..MODULES {
            let source = if index + 1 == MODULES {
                format!("pub fn value{index}() -> i32 {{ {index} }}")
            } else {
                format!(
                    "pub const next = @import(\"m{}.rue\"); pub fn value{index}() -> i32 {{ {index} }}",
                    index + 1
                )
            };
            dir.write(&format!("m{index}.rue"), &source);
        }

        let result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();

        // ADR-0075: the whole chain is ONE wave, so discovery publishes exactly
        // one input revision no matter how deep it runs. Publishing per import
        // hop instead cost MODULES-1 revisions here — 31 revision mints, ledger
        // appends, batch publications, and validation sweeps — and grew with
        // depth by contract.
        assert_eq!(
            result.input_revision.frontier_round(),
            1,
            "a chain of any depth publishes one discovery revision per wave"
        );
        assert_eq!(result.read_manifest.len(), MODULES);
        assert!(
            parse_sources_materialized(&result.session) <= (MODULES + 2) as u64,
            "frontier staging plus final presentation must remain linear in module count"
        );
        assert!(
            parse_modules_dispatched(&result.session) <= (MODULES * 2) as u64,
            "module parse dispatch must remain linear in module count"
        );
        assert_eq!(
            import_plan_groups_constructed(&result.session),
            (MODULES - 1) as u64,
            "each import occurrence must enter the plan exactly once"
        );
        // ADR-0073: every publication is an append-only overlay, so validation
        // certificates survive the whole discovery chain. Without that, each of
        // the ~MODULES hop-granular rounds expired every certificate and this
        // count grew as rounds times graph size — quadratic in chain depth (961+
        // at this shape). ADR-0075 leaves one publication to expire anything at
        // all, so the count is 1 either way; the bound stays loose against
        // scheduling variation and can only fall as waves remove publications.
        assert!(
            rue_compiler::unstable::validation_certificate_misses(&result.session)
                <= (MODULES as u64) * 8,
            "discovery certificate misses must stay linear in module count"
        );
        // The wave resolves the whole chain against its own running ledger, so
        // the query frontier is dispatched exactly twice: once for the round's
        // starting occurrence, and once more for the closing round, which roots
        // in the wave's fanout (MODULES-1 occurrences) and then owes the whole
        // plan one closure rooting (MODULES-1 again) — 1 + 31 + 31 = 63 here.
        // Publishing per hop instead cost 93 at this shape, and rooting the
        // whole plan every round cost 527 and grew quadratically with depth.
        // The wave resolves the whole chain against its own running ledger, so
        // the query frontier is dispatched exactly twice: once for the round's
        // starting occurrence, and once more for the closing round, which roots
        // in the wave's fanout (MODULES-1 occurrences) — 1 + 31 = 32 here.
        //
        // The closing round used to owe the whole plan one more rooting
        // (MODULES-1 again, 63 total). ADR-0075's cumulative witness discharges
        // that debt from the record instead, so the closing dispatch is gone
        // and this is now an exact count rather than a bound.
        assert_eq!(
            import_frontier_roots_requested(&result.session),
            MODULES as u64,
            "frontier dispatch must be the wave's roots alone, with the closing \
             witness proven from the cumulative record"
        );
        assert_eq!(
            result.witness_discharge,
            WitnessDischarge {
                cumulative: 1,
                reroot: 0
            },
            "an ordinary chain closes on the cumulative record"
        );
        // The read half of the same property: the wave reduces exactly the
        // occurrences each hop answered, one accepted source apiece, and the
        // closing round's frontier is empty so it assembles nothing — MODULES-1
        // reads offered in total. Publishing per hop cost 61 (each round also
        // re-reduced its predecessor's fanout occurrences), and re-reducing the
        // whole plan every round offered 528 and grew quadratically with depth.
        assert!(
            result.assembler.plan_reads_reduced() <= MODULES as u64,
            "per-round read volume must stay linear in chain depth, not rounds times plan"
        );
    }

    /// Deterministic per-size counters for the generated import chain below.
    ///
    /// Every field is a work counter published by the compiler, never a clock:
    /// at `-j1` a fresh build of a fixed chain performs a fixed sequence of
    /// query executions, so each field is exactly reproducible.
    #[derive(Clone, Copy)]
    struct ChainScalingCounters {
        module_resolutions: u64,
        module_resolution_visits: u64,
        identity_lookups: u64,
        identity_visits: u64,
        handoff_observations: u64,
        handoff_observation_visits: u64,
        parse_sources_materialized: u64,
        parse_key_entries_compared: u64,
        parse_modules_dispatched: u64,
        parse_invalidation_entries_compared: u64,
        plan_groups: u64,
        frontier_roots: u64,
        plan_reads_reduced: u64,
        close_records_reduced: u64,
        overlay_leaves_published: u64,
        ledger_entries_cloned: u64,
    }

    /// Compile a generated `modules`-deep import chain and read its counters.
    ///
    /// The chain is written programmatically rather than checked in: a fixture
    /// this size exists only to be scaled, and two committed copies of it would
    /// drift from each other and from the shape this gate describes.
    fn chain_scaling_counters(modules: usize) -> ChainScalingCounters {
        let dir = TestDir::new(&format!("chain-scaling-{modules}"));
        let main = dir.write(
            "main.rue",
            r#"const next = @import("m1.rue"); fn main() -> i32 { 0 }"#,
        );
        for index in 1..modules {
            let source = if index + 1 == modules {
                format!("pub fn value{index}() -> i32 {{ {index} }}")
            } else {
                format!(
                    "pub const next = @import(\"m{}.rue\"); pub fn value{index}() -> i32 {{ {index} }}",
                    index + 1
                )
            };
            dir.write(&format!("m{index}.rue"), &source);
        }

        let result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        assert_eq!(result.read_manifest.len(), modules);
        ChainScalingCounters {
            module_resolutions: snapshot_module_resolutions(&result.session),
            module_resolution_visits: snapshot_module_resolution_visits(&result.session),
            identity_lookups: accepted_read_identity_lookups(&result.session),
            identity_visits: accepted_read_identity_visits(&result.session),
            handoff_observations: handoff_observations(&result.session),
            handoff_observation_visits: handoff_observation_visits(&result.session),
            parse_sources_materialized: parse_sources_materialized(&result.session),
            parse_key_entries_compared: parse_key_entries_compared(&result.session),
            parse_modules_dispatched: parse_modules_dispatched(&result.session),
            parse_invalidation_entries_compared: parse_invalidation_entries_compared(
                &result.session,
            ),
            plan_groups: import_plan_groups_constructed(&result.session),
            frontier_roots: import_frontier_roots_requested(&result.session),
            plan_reads_reduced: result.assembler.plan_reads_reduced(),
            close_records_reduced: import_close_records_reduced(&result.session),
            overlay_leaves_published: import_view_overlay_leaves_published(&result.session),
            ledger_entries_cloned: import_view_ledger_entries_cloned(&result.session),
        }
    }

    /// Deep-chain scaling gate: no counter below may grow faster than the
    /// module count does, with headroom.
    ///
    /// WHY THIS EXISTS. The chain test above pins *dispatch* counts — frontier
    /// roots, plan groups, reduced reads, certificate misses — and those bounds
    /// caught the discovery-round regressions they were written for. They
    /// cannot see a regression that dispatches nothing. Two such regressions
    /// shipped and lived: projecting a parsed program resolved each module to
    /// its file by scanning every file in the snapshot, and authorizing a
    /// discovery batch resolved each accepted observation to its manifest entry
    /// by scanning every accepted read. Each is one scan per module over a set
    /// that grows with the program, so each is quadratic in chain depth — and
    /// every counter this compiler published was unchanged by them, at 32
    /// modules and at 1024. They were found by running callgrind over 256- and
    /// 1024-module chains and reading a 15x instruction ratio for 4x the
    /// modules. CI cannot run callgrind and wall clock on a shared host is far
    /// too noisy to gate, so the answer is to make scan-shaped work countable:
    /// `*_lookups` counts the identity questions asked, `*_visits` counts the
    /// positions examined answering them, and their ratio is exactly what an
    /// index-versus-scan regression moves.
    ///
    /// The handoff pair extends that shape past discovery into the query
    /// runtime (RUE-1579). Recording an attempt handoff deduplicates it by
    /// pointer identity against everything the same observation scope already
    /// holds, so a scope that starts retaining live lifecycles turns each
    /// observation into a walk over the ones before it — the same quadratic
    /// with no dispatch to show for it. That site measured superlinear once
    /// under callgrind and is linear now; counting it is what keeps it so.
    ///
    /// SIZES. 64 and 256 modules: a 4x span, wide enough that a quadratic term
    /// shows as ~16x against the ~4x asserted here, and cheap enough for the
    /// premerge tier — the two compiles together run in well under a second.
    ///
    /// HEADROOM. The bound is the size ratio times 1.5. Nothing here is
    /// expected to beat linear, but several of these counters carry an honest
    /// n-log-n term: the snapshot and the accepted-read manifest are
    /// size-tiered segment sequences whose segment count grows with log n, and
    /// discovery's ordered `BTreeMap`/`BTreeSet` bookkeeping costs log n per
    /// element. Across this span that factor is log2(256)/log2(64) = 1.33, so
    /// 1.5 admits n-log-n with margin while leaving a quadratic term — which
    /// needs 4.0 — nowhere to hide.
    #[test]
    fn import_chain_identity_resolution_stays_linear_in_depth() {
        const SMALL: usize = 64;
        const LARGE: usize = 256;
        const SIZE_RATIO: f64 = (LARGE / SMALL) as f64;
        /// See HEADROOM above: admits an n-log-n term, excludes a quadratic one.
        const HEADROOM: f64 = 1.5;

        let small = chain_scaling_counters(SMALL);
        let large = chain_scaling_counters(LARGE);

        // A counter that stopped being incremented would make every ratio below
        // pass for free, so require the two new counters to have observed at
        // least one question per module before reading their growth.
        for (label, counters, modules) in
            [("64-module", &small, SMALL), ("256-module", &large, LARGE)]
        {
            assert!(
                counters.module_resolutions >= modules as u64,
                "{label} chain: every module is resolved to its file at least once"
            );
            assert!(
                counters.module_resolution_visits >= counters.module_resolutions,
                "{label} chain: a resolution examines at least one snapshot position"
            );
            assert!(
                counters.identity_lookups >= modules as u64 - 1,
                "{label} chain: every accepted import observation is authorized"
            );
            assert!(
                counters.identity_visits >= counters.identity_lookups,
                "{label} chain: a lookup examines at least one manifest entry"
            );
            assert!(
                counters.handoff_observations >= modules as u64,
                "{label} chain: every module's published work is observed as a handoff"
            );
            assert!(
                counters.handoff_observation_visits >= counters.handoff_observations,
                "{label} chain: an observation examines at least one scope position"
            );
        }

        let mut violations = Vec::new();
        for (label, small_value, large_value) in [
            (
                "snapshot module resolutions",
                small.module_resolutions,
                large.module_resolutions,
            ),
            (
                "snapshot module resolution visits",
                small.module_resolution_visits,
                large.module_resolution_visits,
            ),
            (
                "accepted-read identity lookups",
                small.identity_lookups,
                large.identity_lookups,
            ),
            (
                "accepted-read identity visits",
                small.identity_visits,
                large.identity_visits,
            ),
            (
                "handoff observations",
                small.handoff_observations,
                large.handoff_observations,
            ),
            (
                "handoff observation visits",
                small.handoff_observation_visits,
                large.handoff_observation_visits,
            ),
            (
                "parse sources materialized",
                small.parse_sources_materialized,
                large.parse_sources_materialized,
            ),
            (
                "parse key entries compared",
                small.parse_key_entries_compared,
                large.parse_key_entries_compared,
            ),
            (
                "parse modules dispatched",
                small.parse_modules_dispatched,
                large.parse_modules_dispatched,
            ),
            (
                "parse invalidation entries compared",
                small.parse_invalidation_entries_compared,
                large.parse_invalidation_entries_compared,
            ),
            ("import plan groups", small.plan_groups, large.plan_groups),
            (
                "import frontier roots",
                small.frontier_roots,
                large.frontier_roots,
            ),
            (
                "plan reads reduced",
                small.plan_reads_reduced,
                large.plan_reads_reduced,
            ),
            (
                "close records reduced",
                small.close_records_reduced,
                large.close_records_reduced,
            ),
            (
                "overlay leaves published",
                small.overlay_leaves_published,
                large.overlay_leaves_published,
            ),
            (
                "ledger entries cloned",
                small.ledger_entries_cloned,
                large.ledger_entries_cloned,
            ),
        ] {
            let ratio = large_value as f64 / small_value.max(1) as f64;
            if ratio > SIZE_RATIO * HEADROOM {
                // Report every violating counter rather than only the first: a
                // regression usually moves several at once, and which ones move
                // together is what names the site.
                violations.push(format!(
                    "{label}: {small_value} at {SMALL} modules grew to {large_value} at \
                     {LARGE} ({ratio:.2}x for {SIZE_RATIO}x the modules)"
                ));
            }
        }
        assert!(
            violations.is_empty(),
            "deep-chain work must stay linear in module count; the bound is {:.2}x \
             ({SIZE_RATIO}x the modules times {HEADROOM} headroom):\n  {}",
            SIZE_RATIO * HEADROOM,
            violations.join("\n  ")
        );
    }

    /// A candidate that misses on its first group is answered but NOT concluded:
    /// the occurrence still owes its next candidate an operation. Under policy
    /// v2 the only multi-group occurrence is `std`: the vendored
    /// `{root}/std/_std.rue` is probed absent here, so the occurrence is
    /// answered but still owes the toolchain root's facade an operation.
    ///
    /// The contract this pins is unchanged by ADR-0075 — an occurrence that is
    /// answered but still open must be carried forward, and dropping it loses
    /// the standard library — the wave keeps the occurrence in its open set and
    /// derives its next candidate at the next hop, instead of a later round
    /// re-rooting it.
    #[test]
    fn import_occurrence_answered_but_still_open_is_carried_across_wave_hops() {
        let dir = TestDir::new("open-occurrence-reroot");
        let stdlib = TestDir::new("open-occurrence-reroot-std");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("sub/leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        dir.write(
            "sub/leaf.rue",
            r#"const s = @import("std"); pub fn value() -> i32 { 7 }"#,
        );
        stdlib.write("_std.rue", "pub fn std_value() -> i32 { 1 }");
        let std_root = fs::canonicalize(&stdlib.path).unwrap();

        let result =
            discover_and_load_imports(main.to_str().unwrap(), None, Some(&std_root)).unwrap();

        assert_eq!(result.read_manifest.len(), 3);
        assert!(
            result
                .read_manifest
                .iter()
                .any(|entry| entry.module().as_str().starts_with("\0rue-std/")),
            "the second candidate of the still-open occurrence must be resolved"
        );
        // One wave: the leaf, the absent vendored std probe, then the toolchain
        // facade the second candidate resolves to. Publishing per hop minted
        // separate revisions for the same reads.
        assert_eq!(result.input_revision.frontier_round(), 1);
    }

    #[test]
    fn watch_inputs_include_absent_vendored_std_candidate() {
        let project = TestDir::new("watch-absent-vendored-std-project");
        let stdlib = TestDir::new("watch-absent-vendored-std-toolchain");
        let main = project.write(
            "main.rue",
            r#"const std = @import("std"); fn main() -> i32 { 0 }"#,
        );
        stdlib.write("_std.rue", "pub fn std_value() -> i32 { 1 }");
        let std_root = fs::canonicalize(&stdlib.path).unwrap();
        let result =
            discover_and_load_imports(main.to_str().unwrap(), None, Some(&std_root)).unwrap();
        let expected = project.path.join("std/_std.rue");

        assert!(
            result.watch_inputs().iter().any(|input| {
                input.expected_fingerprint().is_none()
                    && input.requested_path() == expected.as_path()
            }),
            "watch inputs must retain the absent vendored candidate: {}",
            expected.display()
        );
    }

    #[test]
    fn empty_std_root_remains_unconfigured_across_reload() {
        let dir = TestDir::new("empty-std-root");
        let main = dir.write("main.rue", "fn main() -> i32 { 0 }");
        let mut result =
            discover_and_load_imports(main.to_str().unwrap(), None, Some(Path::new("")))
                .expect("an empty std path means no configured toolchain");

        assert!(result.std_root.is_none());
        reload_from_filesystem(&mut result, None)
            .expect("reload preserves the empty-path contract");
        assert!(result.std_root.is_none());
    }

    /// ADR-0075 stamp atomicity: a wave publishes one revision covering reads
    /// taken across its whole closure, so a source rewritten after it was read
    /// and before the wave publishes must be caught as a batch, fail-closed.
    ///
    /// The hook fires in exactly that window — after the wave's last hop, before
    /// its stamp verification — and rewrites a source the wave read on its FIRST
    /// hop. The wave is discarded and re-run against the settled filesystem, and
    /// the revision that does publish carries the rewritten bytes with every
    /// recorded read verifying. No revision can mix a stale read with a fresh
    /// one, because one disagreement discards the whole wave.
    #[test]
    fn a_source_rewritten_mid_wave_forces_a_fail_closed_wave_rerun() {
        let dir = TestDir::new("wave-stamp-atomicity");
        let main = dir.write(
            "main.rue",
            r#"const a = @import("a.rue"); fn main() -> i32 { a.value() }"#,
        );
        dir.write(
            "a.rue",
            r#"pub const b = @import("b.rue"); pub fn value() -> i32 { b.value() + 1 }"#,
        );
        dir.write("b.rue", "pub fn value() -> i32 { 2 }");
        let rewritten =
            r#"pub const b = @import("b.rue"); pub fn value() -> i32 { b.value() + 9 }"#;

        let path = dir.path.join("a.rue");
        let fired = std::cell::Cell::new(false);
        WAVE_STAMP_RERUNS.with(|count| count.set(0));
        WAVE_PUBLISH_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                if !fired.replace(true) {
                    fs::write(&path, rewritten).unwrap();
                }
            }));
        });
        let result = discover_and_load_imports(main.to_str().unwrap(), None, None);
        WAVE_PUBLISH_HOOK.with(|hook| *hook.borrow_mut() = None);
        let result = result.expect("a re-run wave closes against the settled filesystem");

        assert_eq!(
            WAVE_STAMP_RERUNS.with(std::cell::Cell::get),
            1,
            "the mid-wave rewrite must discard exactly one wave"
        );
        assert_eq!(result.read_manifest.len(), 3);
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| source.source.contains("b.value() + 9")),
            "the published revision must carry the rewritten source, never the stale read"
        );
        for entry in result.read_manifest.iter() {
            let metadata = fs::metadata(entry.canonical_path()).expect("a published read exists");
            assert_eq!(
                physical_file_identity(&metadata),
                entry.metadata_identity(),
                "every recorded read of the published revision verifies"
            );
            assert_eq!(
                file_metadata_fingerprint(&metadata),
                entry.metadata_fingerprint(),
                "every recorded read of the published revision verifies"
            );
        }
    }

    /// A re-observation that fails commits nothing, so the module whose bytes
    /// made it fail joins no closure — and if that module was never in one, it
    /// is in no watch input either. The attempt's own record of what it read
    /// is the only account of it, and it is what lets a watcher tell the next
    /// edit to that module from a bare retry (RUE-2103).
    #[test]
    fn a_failed_reobservation_records_the_module_it_could_not_close_over() {
        let dir = TestDir::new("failed-attempt-reads");
        let main = dir.write(
            "main.rue",
            r#"const helper = @import("helper.rue"); fn main() -> i32 { helper.value() }"#,
        );
        let helper = dir.write("helper.rue", "pub fn value() -> i32 { 1 }");
        // Broken on disk from the start, and imported by nobody.
        let extra = dir.write("extra.rue", "pub fn broken() -> i32 { 2");
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let names = |reads: &[AttemptedRead]| {
            reads
                .iter()
                .map(|read| {
                    Path::new(read.requested_path.as_ref())
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(names(result.attempted_reads()), ["helper.rue", "main.rue"]);

        // Wire it in. Discovery reads it, fails to parse it, and commits none
        // of the revision that read it.
        fs::write(
            &helper,
            r#"const extra = @import("extra.rue"); pub fn value() -> i32 { extra.broken() }"#,
        )
        .unwrap();
        assert!(reload_from_filesystem(&mut result, None).is_err());
        assert!(
            !result
                .watch_inputs()
                .iter()
                .any(|input| input.requested_path().ends_with("extra.rue")),
            "a failed attempt commits nothing, so the closure is still the last successful one"
        );
        let failed = result.attempted_reads().to_vec();
        assert_eq!(names(&failed), ["extra.rue", "helper.rue", "main.rue"]);

        // Retrying over the same bytes reads the same thing, which is what
        // makes the repeat recognizable as one.
        assert!(reload_from_filesystem(&mut result, None).is_err());
        assert_eq!(result.attempted_reads(), failed);

        // Editing the module records something else, even though the file set
        // and every path in it is identical: the record is content-derived.
        fs::write(&extra, "pub fn broken() -> i32 { 41").unwrap();
        assert!(reload_from_filesystem(&mut result, None).is_err());
        assert_eq!(names(result.attempted_reads()), names(&failed));
        assert_ne!(result.attempted_reads(), failed);

        // Content-derived and nothing else. That edit moved the length and the
        // modification time along with the bytes, so it cannot tell a content
        // key from a metadata one; restamping the file without writing a byte
        // can, and must record exactly what the read before it did.
        let edited = result.attempted_reads().to_vec();
        let now = std::time::SystemTime::now();
        fs::OpenOptions::new()
            .write(true)
            .open(&extra)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(now).set_modified(now))
            .unwrap();
        assert!(reload_from_filesystem(&mut result, None).is_err());
        assert_eq!(result.attempted_reads(), edited);

        // And a repair puts it in the committed closure, where it belongs.
        fs::write(&extra, "pub fn broken() -> i32 { 41 }").unwrap();
        reload_from_filesystem(&mut result, None).unwrap();
        assert!(
            result
                .watch_inputs()
                .iter()
                .any(|input| input.requested_path().ends_with("extra.rue"))
        );
        assert_eq!(
            names(result.attempted_reads()),
            ["extra.rue", "helper.rue", "main.rue"]
        );
    }

    /// The same contract one step earlier in the read: a module that is
    /// present but that no attempt can turn into source at all — undecodable
    /// bytes, a directory in its place — has no accepted bytes to fingerprint,
    /// so recording only accepted reads left it with nothing for the watcher to
    /// observe and every save after the first was silent (RUE-2105).
    #[test]
    fn a_failed_reobservation_records_a_module_it_could_not_read_at_all() {
        let dir = TestDir::new("failed-attempt-unreadable");
        let main = dir.write(
            "main.rue",
            r#"const helper = @import("helper.rue"); fn main() -> i32 { helper.value() }"#,
        );
        let helper = dir.write("helper.rue", "pub fn value() -> i32 { 1 }");
        let extra = dir.path.join("extra.rue");
        // Present, readable as bytes, and not source: the shape an editor
        // produces by saving a binary file over a module.
        fs::write(&extra, b"pub fn broken() -> i32 { \xff\xfe 2 }\n").unwrap();
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let named = |reads: &[AttemptedRead], name: &str| {
            reads
                .iter()
                .find(|read| read.requested_path.ends_with(name))
                .cloned()
        };
        let names = |reads: &[AttemptedRead]| {
            reads
                .iter()
                .map(|read| {
                    Path::new(read.requested_path.as_ref())
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect::<Vec<_>>()
        };
        assert!(named(result.attempted_reads(), "extra.rue").is_none());

        // Wire it in. The read itself fails, so nothing about it reaches the
        // accepted-read manifest — the attempt's own record is the only account.
        fs::write(
            &helper,
            r#"const extra = @import("extra.rue"); pub fn value() -> i32 { extra.broken() }"#,
        )
        .unwrap();
        assert!(reload_from_filesystem(&mut result, None).is_err());
        assert!(
            !result
                .watch_inputs()
                .iter()
                .any(|input| input.requested_path().ends_with("extra.rue")),
            "a failed attempt commits nothing, so the closure is still the last successful one"
        );
        assert_eq!(
            names(result.attempted_reads()),
            ["extra.rue", "helper.rue", "main.rue"]
        );
        let undecodable = named(result.attempted_reads(), "extra.rue").unwrap();
        assert!(matches!(
            undecodable.outcome,
            AttemptedReadOutcome::Failed { .. }
        ));

        // A bare retry over the same bytes records the same thing, which is
        // what makes a repeat recognizable as one.
        let failed = result.attempted_reads().to_vec();
        assert!(reload_from_filesystem(&mut result, None).is_err());
        assert_eq!(result.attempted_reads(), failed);

        // Editing it records something else, even though it is still exactly
        // as unreadable and the failure renders identically.
        fs::write(&extra, b"pub fn broken() -> i32 { \xff\xfe 41 }\n").unwrap();
        assert!(reload_from_filesystem(&mut result, None).is_err());
        assert_eq!(names(result.attempted_reads()), names(&failed));
        assert_ne!(result.attempted_reads(), failed);

        // Content-derived, on the same terms as the accepted half: a save that
        // moves the modification time without moving a byte is not a revision
        // anyone asked to hear about.
        let edited = result.attempted_reads().to_vec();
        let now = std::time::SystemTime::now();
        fs::OpenOptions::new()
            .write(true)
            .open(&extra)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(now).set_modified(now))
            .unwrap();
        assert!(reload_from_filesystem(&mut result, None).is_err());
        assert_eq!(result.attempted_reads(), edited);

        // A directory in the module's place is the other shape of the same
        // failure, and it is a different record even though the path is the
        // same and no bytes were read in either case.
        fs::remove_file(&extra).unwrap();
        fs::create_dir(&extra).unwrap();
        assert!(reload_from_filesystem(&mut result, None).is_err());
        assert_eq!(names(result.attempted_reads()), names(&failed));
        let directory = named(result.attempted_reads(), "extra.rue").unwrap();
        assert_ne!(directory, undecodable);
        assert!(matches!(
            directory.outcome,
            AttemptedReadOutcome::Failed { .. }
        ));

        // And a repair puts it in the committed closure. The accepted record
        // for the path can never be mistaken for either failed one, whatever
        // the fingerprints happen to be.
        fs::remove_dir(&extra).unwrap();
        fs::write(&extra, "pub fn broken() -> i32 { 41 }").unwrap();
        reload_from_filesystem(&mut result, None).unwrap();
        assert!(
            result
                .watch_inputs()
                .iter()
                .any(|input| input.requested_path().ends_with("extra.rue"))
        );
        let accepted = named(result.attempted_reads(), "extra.rue").unwrap();
        assert!(matches!(
            accepted.outcome,
            AttemptedReadOutcome::Accepted { .. }
        ));
        assert_ne!(accepted, undecodable);
        assert_ne!(accepted, directory);
    }

    /// A named pipe where a module belongs is classified, never opened.
    ///
    /// Every loader route decides a candidate's fate from `is_file()` and
    /// opens nothing that is not a regular file, which is what keeps a pipe,
    /// socket, or device in a module's place from blocking the compiler. The
    /// record of a read the attempt could *not* accept runs on exactly those
    /// paths and has to hold the same order: `open` on a pipe with no writer
    /// never returns, so reaching for its bytes wedges the observation and,
    /// with it, the watch retry that asked for one (RUE-2105).
    ///
    /// The assertion that matters is therefore that the call comes back.
    #[cfg(unix)]
    #[test]
    fn a_named_pipe_in_a_modules_place_is_recorded_without_opening_it() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::FileTypeExt;

        let dir = TestDir::new("failed-attempt-named-pipe");
        let main = dir.write(
            "main.rue",
            r#"const helper = @import("helper.rue"); fn main() -> i32 { helper.value() }"#,
        );
        let helper = dir.write("helper.rue", "pub fn value() -> i32 { 1 }");
        let extra = dir.path.join("extra.rue");
        let name = std::ffi::CString::new(extra.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0);
        assert!(
            fs::symlink_metadata(&extra).unwrap().file_type().is_fifo(),
            "the fixture has to actually be a pipe for this to test anything"
        );

        // Bounded off-thread, because the failure this pins is a call that
        // never returns rather than one that returns the wrong thing: an
        // in-line version of this test hangs the whole suite instead of
        // failing it.
        let (report, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
            // Wire the pipe into the closure for the first time.
            fs::write(
                &helper,
                r#"const extra = @import("extra.rue"); pub fn value() -> i32 { extra.broken() }"#,
            )
            .unwrap();
            let rejected = reload_from_filesystem(&mut result, None).is_err();
            let recorded = result
                .attempted_reads()
                .iter()
                .find(|read| read.requested_path.ends_with("extra.rue"))
                .cloned();
            report.send((rejected, recorded)).ok();
        });
        let (rejected, recorded) = answer
            .recv_timeout(Duration::from_secs(30))
            .expect("observing a module's place must never wait for a pipe's writer");

        assert!(rejected, "a named pipe is not a regular source file");
        let recorded = recorded.expect("the candidate it could not read is on the record");
        assert!(matches!(
            recorded.outcome,
            AttemptedReadOutcome::Failed { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn watch_fingerprint_never_reads_a_directory_or_named_pipe() {
        use std::os::unix::ffi::OsStrExt;

        let dir = TestDir::new("watch-fingerprint-non-file");
        let directory = dir.path.join("module.rue");
        fs::create_dir(&directory).unwrap();
        assert!(WatchFingerprint::read(&directory).is_none());

        let pipe = dir.path.join("pipe.rue");
        let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0);
        assert!(WatchFingerprint::read(&pipe).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn canonical_denial_watches_only_the_route_until_it_becomes_allowed() {
        let project = TestDir::new("watch-canonical-denial-project");
        let stdlib = TestDir::new("watch-canonical-denial-stdlib");
        let main = project.write("main.rue", FALLIBLE_ROOT);
        let denied = project.write("outside.rue", MALFORMED_OPTION);
        let allowed = stdlib.write("allowed.rue", VALID_OPTION);
        let alias = stdlib.path.join("option.rue");
        std::os::unix::fs::symlink(&denied, &alias).unwrap();
        let std_root = fs::canonicalize(&stdlib.path).unwrap();
        let mut loaded =
            discover_and_load_imports(main.to_str().unwrap(), None, Some(&std_root)).unwrap();
        let failure = acquire_reached_toolchain_modules(&mut loaded, &CompileOptions::default())
            .expect_err("the reached module escapes the trusted root");
        assert!(matches!(failure, SourceLoadError::HermeticDenial(_)));
        let attempted = loaded
            .attempted_reads()
            .iter()
            .find(|read| Path::new(read.requested_path.as_ref()) == std_root.join("option.rue"))
            .expect("the actual acquisition must publish its denied route")
            .clone();
        assert!(!attempted.changed());
        fs::write(&denied, "changed denied contents").unwrap();
        assert!(!attempted.changed(), "denied contents are not watched");
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&allowed, &alias).unwrap();
        assert!(attempted.changed(), "retargeting must wake the watcher");
        reload_from_filesystem(&mut loaded, None).unwrap();
        acquire_reached_toolchain_modules(&mut loaded, &CompileOptions::default())
            .expect("the retargeted trusted module can be acquired");
        assert!(contains_trusted_option(&loaded.source_snapshot));
    }

    #[test]
    fn superseded_reobserve_after_partial_candidate_stage_preserves_committed_revision_and_recovers()
     {
        let dir = TestDir::new("superseded-reobserve-stage");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let leaf = dir.write("leaf.rue", "pub fn value() -> i32 { 1 }");
        dir.write("next.rue", "pub fn value() -> i32 { 9 }");
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let committed_revision = result.revision.source_revision().clone();
        let committed_snapshot = result.source_snapshot.clone();
        let committed_reads = result.read_manifest.clone();
        let committed_watch_inputs = result.watch_inputs();
        let committed_assembler = result.assembler.snapshot().unwrap();
        let committed_semantic =
            rooted_cfg(&mut result.session, &CompileOptions::default()).unwrap();
        let committed_invalidations = frontend_query_invalidations(&result.session);

        fs::write(
            &leaf,
            r#"pub const next = @import("next.rue"); pub fn value() -> i32 { next.value() }"#,
        )
        .unwrap();
        let superseded = std::rc::Rc::new(std::cell::Cell::new(false));
        let supersede_from_hook = superseded.clone();
        IMPORT_STAGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |revision| {
                if revision.frontier_round() > 0 {
                    supersede_from_hook.set(true);
                }
            }));
        });
        let probe = || superseded.get();
        let outcome = reload_from_filesystem(&mut result, Some(&probe));
        IMPORT_STAGE_HOOK.with(|hook| *hook.borrow_mut() = None);

        assert!(matches!(outcome, Err(SourceLoadError::Superseded)));
        assert_eq!(result.revision.source_revision(), &committed_revision);
        assert_eq!(
            exact_snapshot_projection(&result.source_snapshot),
            exact_snapshot_projection(&committed_snapshot)
        );
        assert_eq!(result.read_manifest, committed_reads);
        assert_eq!(result.watch_inputs(), committed_watch_inputs);
        assert_eq!(
            exact_snapshot_projection(&result.assembler.snapshot().unwrap()),
            exact_snapshot_projection(&committed_assembler)
        );
        assert!(
            result
                .source_snapshot
                .files()
                .all(|source| !source.source.contains("next.value()")),
            "a superseded candidate stage must not replace the host's committed source snapshot"
        );
        assert!(
            result
                .source_snapshot
                .source_revision()
                .modules()
                .iter()
                .all(|module| module.module.as_str() != "next.rue"),
            "the source published by the partial wave must stay outside the committed snapshot"
        );
        let session_revision = committed_import_discovery(&result.session)
            .expect("the retained session keeps its last good discovery");
        assert_eq!(
            session_revision.source_revision(),
            &committed_revision,
            "a superseded open attempt must not replace the session's committed graph"
        );
        let restored_semantic = rooted_cfg(&mut result.session, &CompileOptions::default())
            .expect("public semantic queries continue serving the last closed revision");
        assert_same_rooted_cfg_identity(&committed_semantic, &restored_semantic);
        assert_eq!(
            frontend_query_invalidations(&result.session),
            committed_invalidations,
            "rollback must reselect the committed terminal without invalidating its semantic cone"
        );

        reload_from_filesystem(&mut result, None)
            .expect("the next observation recovers from the discarded attempt");
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| source.source.contains("next.value()")),
            "the recovery attempt must close against the newest source bytes"
        );
        assert!(
            result
                .source_snapshot
                .source_revision()
                .modules()
                .iter()
                .any(|module| module.module.as_str() == "next.rue"),
            "recovery must publish the newly reached source"
        );
        rooted_cfg(&mut result.session, &CompileOptions::default())
            .expect("the recovered graph must reach semantic analysis");
    }

    #[test]
    fn supersession_after_wave_reads_aborts_before_publication() {
        let dir = TestDir::new("superseded-reobserve-wave");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let leaf = dir.write("leaf.rue", "pub fn value() -> i32 { 1 }");
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let committed_revision = result.revision.source_revision().clone();
        let committed_snapshot = result.source_snapshot.clone();
        let committed_reads = result.read_manifest.clone();
        let committed_watch_inputs = result.watch_inputs();
        let committed_assembler = result.assembler.snapshot().unwrap();
        let committed_semantic =
            rooted_cfg(&mut result.session, &CompileOptions::default()).unwrap();

        fs::write(&leaf, "pub fn value() -> i32 { 2 }").unwrap();
        let superseded = std::rc::Rc::new(std::cell::Cell::new(false));
        let supersede_from_hook = superseded.clone();
        WAVE_PUBLISH_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || supersede_from_hook.set(true)));
        });
        let probe = || superseded.get();
        let outcome = reload_from_filesystem(&mut result, Some(&probe));
        WAVE_PUBLISH_HOOK.with(|hook| *hook.borrow_mut() = None);

        assert!(matches!(outcome, Err(SourceLoadError::Superseded)));
        assert_eq!(result.revision.source_revision(), &committed_revision);
        assert_eq!(
            exact_snapshot_projection(&result.source_snapshot),
            exact_snapshot_projection(&committed_snapshot)
        );
        assert_eq!(result.read_manifest, committed_reads);
        assert_eq!(result.watch_inputs(), committed_watch_inputs);
        assert_eq!(
            exact_snapshot_projection(&result.assembler.snapshot().unwrap()),
            exact_snapshot_projection(&committed_assembler)
        );
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| source.source.contains("value() -> i32 { 1 }")),
            "the fully read but unpublished wave must not replace committed bytes"
        );
        let session_revision = committed_import_discovery(&result.session)
            .expect("the session restores its prior committed discovery");
        assert_eq!(session_revision.source_revision(), &committed_revision);
        let restored_semantic = rooted_cfg(&mut result.session, &CompileOptions::default())
            .expect("an unpublished wave cannot poison the committed semantic root");
        assert_same_rooted_cfg_identity(&committed_semantic, &restored_semantic);

        reload_from_filesystem(&mut result, None)
            .expect("a fresh observation publishes the newest complete wave");
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| source.source.contains("value() -> i32 { 2 }"))
        );
    }

    #[test]
    fn superseded_failed_stage_restores_the_committed_discovery_selector() {
        let dir = TestDir::new("superseded-failed-stage");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let leaf = dir.write("leaf.rue", "pub fn value() -> i32 { 1 }");
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let committed_revision = result.revision.source_revision().clone();
        let committed_semantic =
            rooted_cfg(&mut result.session, &CompileOptions::default()).unwrap();

        fs::write(&leaf, "pub fn value( -> i32 { 2 }").unwrap();
        let superseded = std::rc::Rc::new(std::cell::Cell::new(false));
        let supersede_from_hook = superseded.clone();
        IMPORT_STAGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_| supersede_from_hook.set(true)));
        });
        let probe = || superseded.get();
        let outcome = reload_from_filesystem(&mut result, Some(&probe));
        IMPORT_STAGE_HOOK.with(|hook| *hook.borrow_mut() = None);

        assert!(matches!(outcome, Err(SourceLoadError::Superseded)));
        let committed = committed_import_discovery(&result.session)
            .expect("the failed candidate selector is replaced by the committed discovery");
        assert_eq!(committed.source_revision(), &committed_revision);
        let restored = rooted_cfg(&mut result.session, &CompileOptions::default())
            .expect("failed candidate diagnostics cannot shadow the committed semantic root");
        assert_same_rooted_cfg_identity(&committed_semantic, &restored);
    }

    #[test]
    fn supersession_during_failed_close_restores_the_committed_revision() {
        let dir = TestDir::new("superseded-failed-close");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let leaf = dir.write("leaf.rue", "pub fn value() -> i32 { 1 }");
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let committed_revision = result.revision.source_revision().clone();
        let committed_semantic =
            rooted_cfg(&mut result.session, &CompileOptions::default()).unwrap();

        fs::remove_file(&leaf).unwrap();
        let superseded = std::rc::Rc::new(std::cell::Cell::new(false));
        let supersede_from_hook = superseded.clone();
        IMPORT_FAILED_CLOSE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || supersede_from_hook.set(true)));
        });
        let probe = || superseded.get();
        let outcome = reload_from_filesystem(&mut result, Some(&probe));
        IMPORT_FAILED_CLOSE_HOOK.with(|hook| *hook.borrow_mut() = None);

        assert!(matches!(outcome, Err(SourceLoadError::Superseded)));
        let committed = committed_import_discovery(&result.session)
            .expect("the obsolete failed close cannot replace the committed discovery");
        assert_eq!(committed.source_revision(), &committed_revision);
        let restored = rooted_cfg(&mut result.session, &CompileOptions::default())
            .expect("failed-close supersession restores the committed semantic root");
        assert_same_rooted_cfg_identity(&committed_semantic, &restored);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_retarget_between_wave_read_and_publication_is_superseded() {
        let dir = TestDir::new("superseded-wave-symlink-route");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("alias.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let first = dir.write("first.rue", "pub fn value() -> i32 { 1 }");
        let second = dir.write("second.rue", "pub fn value() -> i32 { 2 }");
        let alias = dir.path.join("alias.rue");
        std::os::unix::fs::symlink(&first, &alias).unwrap();
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let committed_revision = result.revision.source_revision().clone();

        // Force a fresh wave while its requested alias still resolves to A.
        fs::write(
            &main,
            "const leaf = @import(\"alias.rue\"); fn main() -> i32 { leaf.value() + 0 }",
        )
        .unwrap();
        let superseded = std::rc::Rc::new(std::cell::Cell::new(false));
        let supersede_from_hook = superseded.clone();
        let alias_from_hook = alias.clone();
        let second_from_hook = second.clone();
        let fired = std::rc::Rc::new(std::cell::Cell::new(false));
        let fired_from_hook = fired.clone();
        WAVE_PUBLISH_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                if !fired_from_hook.replace(true) {
                    fs::remove_file(&alias_from_hook).unwrap();
                    std::os::unix::fs::symlink(&second_from_hook, &alias_from_hook).unwrap();
                    supersede_from_hook.set(true);
                }
            }));
        });
        let probe = || superseded.get();
        let outcome = reload_from_filesystem(&mut result, Some(&probe));
        WAVE_PUBLISH_HOOK.with(|hook| *hook.borrow_mut() = None);

        assert!(matches!(outcome, Err(SourceLoadError::Superseded)));
        assert_eq!(result.revision.source_revision(), &committed_revision);
        reload_from_filesystem(&mut result, None)
            .expect("the next observation closes against the retargeted alias");
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| { source.source.contains("value() -> i32 { 2 }") })
        );
    }

    #[cfg(unix)]
    #[test]
    fn retained_root_route_swap_before_close_is_superseded_and_rolled_back() {
        let dir = TestDir::new("superseded-pre-close-root-route");
        let real_main = dir.write(
            "real-main.rue",
            r#"const leaf = @import("leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let leaf = dir.write("leaf.rue", "pub fn value() -> i32 { 1 }");
        let root = dir.path.join("main.rue");
        std::os::unix::fs::symlink(&real_main, &root).unwrap();
        let mut result = discover_and_load_imports(root.to_str().unwrap(), None, None).unwrap();
        let committed_revision = result.revision.source_revision().clone();
        let committed_snapshot = result.source_snapshot.clone();
        let committed_reads = result.read_manifest.clone();
        let committed_watch_inputs = result.watch_inputs();
        let committed_assembler = result.assembler.snapshot().unwrap();
        let committed_semantic =
            rooted_cfg(&mut result.session, &CompileOptions::default()).unwrap();

        fs::write(&leaf, "pub fn value() -> i32 { 2 }").unwrap();
        let original_identity = physical_file_identity(&fs::symlink_metadata(&root).unwrap());
        let replacement = dir.path.join("replacement-main");
        std::os::unix::fs::symlink(&real_main, &replacement).unwrap();
        let replacement_identity =
            physical_file_identity(&fs::symlink_metadata(&replacement).unwrap());
        assert_ne!(
            original_identity, replacement_identity,
            "the test must replace the root spelling with a distinct symlink inode"
        );
        let root_from_hook = root.clone();
        let replacement_from_hook = replacement.clone();
        IMPORT_PRE_CLOSE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                fs::rename(&replacement_from_hook, &root_from_hook).unwrap();
            }));
        });
        let outcome = reload_from_filesystem(&mut result, None);
        IMPORT_PRE_CLOSE_HOOK.with(|hook| *hook.borrow_mut() = None);

        assert!(matches!(outcome, Err(SourceLoadError::Superseded)));
        assert_eq!(result.revision.source_revision(), &committed_revision);
        assert_eq!(
            exact_snapshot_projection(&result.source_snapshot),
            exact_snapshot_projection(&committed_snapshot)
        );
        assert_eq!(result.read_manifest, committed_reads);
        assert_eq!(result.watch_inputs(), committed_watch_inputs);
        assert_eq!(
            exact_snapshot_projection(&result.assembler.snapshot().unwrap()),
            exact_snapshot_projection(&committed_assembler)
        );
        let restored_semantic = rooted_cfg(&mut result.session, &CompileOptions::default())
            .expect("a pre-close route swap cannot poison the committed semantic root");
        assert_same_rooted_cfg_identity(&committed_semantic, &restored_semantic);
        assert_eq!(
            fs::canonicalize(&root).unwrap(),
            fs::canonicalize(&real_main).unwrap()
        );
        assert_eq!(fs::read(&root).unwrap(), fs::read(&real_main).unwrap());

        reload_from_filesystem(&mut result, None)
            .expect("the next retained observation closes over the settled replacement route");
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| source.source.contains("value() -> i32 { 2 }"))
        );
    }

    #[test]
    fn superseded_reobserve_at_close_boundary_keeps_the_new_commit_coherent() {
        let dir = TestDir::new("superseded-reobserve-close");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let leaf = dir.write("leaf.rue", "pub fn value() -> i32 { 1 }");
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();

        fs::write(&leaf, "pub fn value() -> i32 { 2 }").unwrap();
        let superseded = std::rc::Rc::new(std::cell::Cell::new(false));
        let supersede_from_hook = superseded.clone();
        IMPORT_COMMIT_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || supersede_from_hook.set(true)));
        });
        let probe = || superseded.get();
        let outcome = reload_from_filesystem(&mut result, Some(&probe));
        IMPORT_COMMIT_HOOK.with(|hook| *hook.borrow_mut() = None);

        assert!(matches!(outcome, Err(SourceLoadError::Superseded)));
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| source.source.contains("value() -> i32 { 2 }")),
            "supersession after close must keep the newly committed bytes"
        );
        let assembled = result.assembler.snapshot().unwrap();
        assert_eq!(
            assembled.source_revision(),
            result.source_snapshot.source_revision(),
            "host snapshot and assembler must name the same atomic close"
        );
        assert_eq!(
            result.read_manifest,
            result.assembler.accepted_read_manifest(),
            "host and assembler provenance must advance together"
        );
        assert_eq!(
            result.revision.source_revision(),
            result.source_snapshot.source_revision(),
            "the public discovery view must match the installed host snapshot"
        );
        let session_revision = committed_import_discovery(&result.session)
            .expect("the successful close remains the session commit");
        assert_eq!(
            session_revision.source_revision(),
            result.source_snapshot.source_revision(),
            "session and host must agree after post-close supersession"
        );

        reload_from_filesystem(&mut result, None)
            .expect("the next observation continues from the coherent commit");
        rooted_cfg(&mut result.session, &CompileOptions::default())
            .expect("the committed revision remains semantically usable");
    }

    #[test]
    fn repeated_superseded_candidate_stages_keep_the_committed_import_view_pinned() {
        const IMPORT_RETENTION_FLOOR: usize = 64;
        const MODULE_RETENTION_FLOOR: usize = 4096;
        // The bounded FIFO may retain one older selected root beyond its
        // unprotected history floor; this is the same last-good overage the
        // ordinary module-stamp retention contract permits.
        const SELECTED_ROOT_OVERAGE: usize = 1;
        const ABORTS: usize = 70;

        let dir = TestDir::new("superseded-stage-retention");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let leaf = dir.write("leaf.rue", "pub fn value() -> i32 { 1 }");
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let committed_revision = result.revision.source_revision().clone();
        let committed_snapshot = result.source_snapshot.clone();
        let committed_reads = result.read_manifest.clone();
        let committed_watch_inputs = result.watch_inputs();
        let committed_assembler = result.assembler.snapshot().unwrap();
        let committed_semantic =
            rooted_cfg(&mut result.session, &CompileOptions::default()).unwrap();
        let committed_invalidations = frontend_query_invalidations(&result.session);

        for attempt in 0..ABORTS {
            fs::write(
                &leaf,
                format!("pub fn value() -> i32 {{ {} }}", attempt + 2),
            )
            .unwrap();
            let superseded = std::rc::Rc::new(std::cell::Cell::new(false));
            let supersede_from_hook = superseded.clone();
            IMPORT_STAGE_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move |_| supersede_from_hook.set(true)));
            });
            let probe = || superseded.get();
            let outcome = reload_from_filesystem(&mut result, Some(&probe));
            IMPORT_STAGE_HOOK.with(|hook| *hook.borrow_mut() = None);

            assert!(
                matches!(outcome, Err(SourceLoadError::Superseded)),
                "candidate attempt {attempt} must be superseded after staging"
            );
            assert_eq!(
                result.revision.source_revision(),
                &committed_revision,
                "candidate attempt {attempt} must restore the committed revision"
            );
            assert_eq!(
                exact_snapshot_projection(&result.source_snapshot),
                exact_snapshot_projection(&committed_snapshot),
                "candidate attempt {attempt} must preserve the exact host snapshot"
            );
            assert_eq!(
                result.read_manifest, committed_reads,
                "candidate attempt {attempt} must preserve accepted-read provenance"
            );
            assert_eq!(
                result.watch_inputs(),
                committed_watch_inputs,
                "candidate attempt {attempt} must preserve the exact watch baseline"
            );
            assert_eq!(
                exact_snapshot_projection(&result.assembler.snapshot().unwrap()),
                exact_snapshot_projection(&committed_assembler),
                "candidate attempt {attempt} must preserve assembler identity"
            );
        }

        let restored_semantic = rooted_cfg(&mut result.session, &CompileOptions::default())
            .expect("the committed view survives pressure beyond the 64-view retention cap");
        assert_same_rooted_cfg_identity(&committed_semantic, &restored_semantic);
        assert_eq!(
            frontend_query_invalidations(&result.session),
            committed_invalidations,
            "repeated rollback must not invalidate the committed semantic cone"
        );
        let retention = result.session.unstable_metrics().retention();
        assert!(
            retention.retained_module_input_views <= MODULE_RETENTION_FLOOR + SELECTED_ROOT_OVERAGE,
            "module-input history must remain within its floor plus selected root while the committed root is pinned; got {}",
            retention.retained_module_input_views,
        );
        assert!(
            retention.retained_import_input_views <= IMPORT_RETENTION_FLOOR + SELECTED_ROOT_OVERAGE,
            "import-input history must remain within its floor plus selected root while the committed root is pinned; got {}",
            retention.retained_import_input_views,
        );

        reload_from_filesystem(&mut result, None)
            .expect("a fresh request still closes after repeated superseded stages");
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| source.source.contains("value() -> i32 { 71 }")),
            "recovery must publish the newest bytes after retention pressure"
        );
        rooted_cfg(&mut result.session, &CompileOptions::default())
            .expect("the newest source must reach semantic analysis after retention pressure");
    }

    /// ADR-0075 determinism: the ledger's read order and the revision's contents
    /// are properties of the compiler's candidate policy, not of how many query
    /// workers happen to be running. A wave dedupes host operations and derives
    /// each hop from its own ledger, so both must be identical across worker
    /// counts and across repeated runs.
    #[test]
    fn wave_ledger_order_and_contents_are_independent_of_worker_count() {
        fn discover(dir: &TestDir, jobs: usize) -> (String, Vec<String>, u64) {
            let configuration = rue_compiler::CompilerSessionConfig::with_workers(jobs)
                .expect("worker determinism test must use a valid configuration");
            let result = discover_and_load_imports_with_configuration(
                dir.path.join("main.rue").to_str().unwrap(),
                None,
                None,
                configuration,
                &HostPathContext::capture().unwrap(),
            )
            .unwrap();
            let modules = result
                .source_snapshot
                .source_revision()
                .modules()
                .iter()
                .map(|revision| revision.module.as_str().to_owned())
                .collect();
            (
                rue_compiler::unstable::import_discovery_observation_ledger_debug(&result.revision),
                modules,
                result.input_revision.frontier_round(),
            )
        }

        // A shape with real ordering pressure: same-depth siblings, a deeper
        // chain, and one occurrence whose first candidate misses beside its
        // importer and is answered at the project root.
        let dir = TestDir::new("wave-determinism");
        dir.write(
            "main.rue",
            r#"const a = @import("a.rue"); const d = @import("sub/d.rue"); fn main() -> i32 { a.value() + d.value() }"#,
        );
        dir.write(
            "a.rue",
            r#"pub const b = @import("b.rue"); pub const c = @import("c.rue"); pub fn value() -> i32 { b.value() + c.value() }"#,
        );
        dir.write(
            "b.rue",
            r#"pub const shared = @import("shared.rue"); pub fn value() -> i32 { shared.value() }"#,
        );
        dir.write("c.rue", "pub fn value() -> i32 { 3 }");
        dir.write(
            "sub/d.rue",
            r#"pub const shared = @import("shared.rue"); pub fn value() -> i32 { shared.value() }"#,
        );
        dir.write("shared.rue", "pub fn value() -> i32 { 7 }");

        let single = discover(&dir, 1);
        let repeat = discover(&dir, 1);
        let parallel = discover(&dir, 4);

        assert_eq!(single, repeat, "discovery must be reproducible run to run");
        assert_eq!(
            single, parallel,
            "ledger read order and revision contents must not depend on worker count"
        );
        assert_eq!(single.2, 1, "this closure is one wave");
        assert_eq!(single.1.len(), 6);
    }

    fn module_source_id(
        result: &ImportDiscoveryResult,
        logical_path: &str,
    ) -> rue_compiler::SourceId {
        result
            .source_snapshot
            .source_revision()
            .modules()
            .iter()
            .find(|module| module.module.as_str() == logical_path)
            .expect("test module is present")
            .source
            .clone()
    }

    fn assert_same_rooted_cfg_identity(
        before: &rue_compiler::unstable::RootedCfgOutput,
        after: &rue_compiler::unstable::RootedCfgOutput,
    ) {
        assert_eq!(before.functions().len(), after.functions().len());
        for (before, after) in before.functions().iter().zip(after.functions()) {
            assert_eq!(before.source_name(), after.source_name());
            assert!(
                std::ptr::eq(before.air(), after.air()),
                "{} must reuse the exact committed AIR",
                before.source_name()
            );
            assert!(
                std::ptr::eq(before.cfg(), after.cfg()),
                "{} must reuse the exact committed CFG",
                before.source_name()
            );
            assert!(
                std::ptr::eq(before.type_pool(), after.type_pool()),
                "{} must reuse the exact committed type pool",
                before.source_name()
            );
            assert!(Arc::ptr_eq(before.interner(), after.interner()));
            assert!(Arc::ptr_eq(before.strings(), after.strings()));
        }
    }

    #[test]
    fn tier_b_sweep_reuses_an_identical_out_of_band_rewrite() {
        let dir = TestDir::new("tier-b-identical");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let leaf_source = "pub fn value() -> i32 { 1 }";
        let leaf = dir.write("leaf.rue", leaf_source);
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let source_id = module_source_id(&result, "leaf.rue");
        let semantic_before = rooted_cfg(&mut result.session, &CompileOptions::default()).unwrap();

        fs::write(&leaf, leaf_source).unwrap();
        reload_from_filesystem(&mut result, None).unwrap();
        let semantic_after = rooted_cfg(&mut result.session, &CompileOptions::default()).unwrap();

        assert_eq!(module_source_id(&result, "leaf.rue"), source_id);
        assert_eq!(
            semantic_before
                .functions()
                .iter()
                .map(|function| function.source_name().to_owned())
                .collect::<Vec<_>>(),
            semantic_after
                .functions()
                .iter()
                .map(|function| function.source_name().to_owned())
                .collect::<Vec<_>>(),
            "an identical rewrite must preserve the canonical semantic projection"
        );
    }

    #[test]
    fn tier_b_sweep_detects_a_changed_out_of_band_rewrite() {
        let dir = TestDir::new("tier-b-changed");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let leaf = dir.write("leaf.rue", "pub fn value() -> i32 { 1 }");
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let source_id = module_source_id(&result, "leaf.rue");

        // Same-length bytes make size useless, and this write happens inside the
        // timestamp window in which an unchanged mtime cannot establish order.
        fs::write(&leaf, "pub fn value() -> i32 { 2 }").unwrap();
        reload_from_filesystem(&mut result, None).unwrap();

        assert_ne!(module_source_id(&result, "leaf.rue"), source_id);
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| source.source.contains("value() -> i32 { 2 }"))
        );
    }

    #[test]
    fn too_recent_mtime_forces_hashing_even_when_metadata_matches() {
        let dir = TestDir::new("tier-b-recent-mtime");
        let path = dir.write("leaf.rue", "pub fn value() -> i32 { 1 }");
        let metadata = fs::metadata(path).unwrap();
        let modified = metadata.modified().unwrap();

        assert!(metadata_requires_content_hash(
            physical_file_identity(&metadata),
            file_metadata_fingerprint(&metadata),
            &metadata,
            modified,
        ));
    }

    #[test]
    fn tier_b_reload_reloads_read_policy_and_fails_closed() {
        let dir = TestDir::new("tier-b-policy");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        dir.write("leaf.rue", "pub fn value() -> i32 { 1 }");
        let manifest_path = dir.write("sources.manifest", "main.rue\nleaf.rue\n");
        let manifest = SourceManifest::load(manifest_path.to_str().unwrap()).unwrap();
        let mut result =
            discover_and_load_imports(main.to_str().unwrap(), Some(manifest), None).unwrap();

        fs::write(&manifest_path, "main.rue\n").unwrap();
        match reload_from_filesystem(&mut result, None) {
            Err(SourceLoadError::Compiler { errors, .. }) => {
                let rendered = errors.to_string();
                assert!(rendered.contains("source manifest"), "{rendered}");
                assert!(rendered.contains("leaf.rue"), "{rendered}");
            }
            Err(other) => panic!("policy change escaped typed diagnostics: {other:?}"),
            Ok(()) => panic!("policy change reused a now-denied read"),
        }
    }

    #[test]
    fn failed_reobserve_error_owns_attempted_snapshot_after_predecessor_mutation() {
        let dir = TestDir::new("owned-failed-reobserve-snapshot");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let leaf = dir.write("leaf.rue", "pub fn value() -> i32 { 1 }");
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();

        fs::write(&leaf, "pub fn value() -> i32 {").unwrap();
        let error = reload_from_filesystem(&mut result, None)
            .expect_err("the changed import closure must fail before commit");
        let SourceLoadError::Compiler { snapshot, errors } = error else {
            panic!("expected owned compiler diagnostics, got {error:?}");
        };
        let snapshot = snapshot.expect("failed closure must carry its attempted snapshot");
        let attempted_source = snapshot
            .files()
            .find(|source| source.path.ends_with("leaf.rue"))
            .expect("the attempted snapshot retains the failing source")
            .source
            .to_owned();

        // The retained error is consumed after a later observation has repaired
        // the host and the failing file has changed again. Rendering must still
        // use the attempted snapshot captured with this error.
        fs::write(&leaf, "pub fn value() -> i32 { 2 }").unwrap();
        reload_from_filesystem(&mut result, None).unwrap();
        fs::remove_file(&leaf).unwrap();
        let sources = snapshot
            .files()
            .map(|source| (source.file_id, SourceInfo::new(source.source, source.path)))
            .collect::<Vec<_>>();
        let rendered = MultiFileFormatter::new(sources).format_errors(&errors);
        assert_eq!(attempted_source, "pub fn value() -> i32 {");
        assert!(rendered.contains("pub fn value() -> i32 {"), "{rendered}");
        assert!(!rendered.contains("value() -> i32 { 2 }"), "{rendered}");
        assert!(
            errors.iter().any(|error| {
                matches!(error.kind, rue_error::ErrorKind::UnexpectedToken { .. })
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn retained_import_symlink_retarget_adopts_new_canonical_source() {
        let dir = TestDir::new("retained-import-symlink");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("alias.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let first = dir.write("first.rue", "pub fn value() -> i32 { 1 }");
        let second = dir.write("second.rue", "pub fn value() -> i32 { 2 }");
        let alias = dir.path.join("alias.rue");
        std::os::unix::fs::symlink(&first, &alias).unwrap();

        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let first_canonical = fs::canonicalize(&first).unwrap();
        assert!(result.read_manifest.iter().any(|entry| {
            entry.requested_path() == alias.to_string_lossy()
                && entry.canonical_path() == first_canonical.to_string_lossy()
        }));

        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&second, &alias).unwrap();
        reload_from_filesystem(&mut result, None).unwrap();

        let second_canonical = fs::canonicalize(&second).unwrap();
        let leaf = result
            .source_snapshot
            .files()
            .find(|source| source.source.contains("value() -> i32 { 2 }"))
            .expect("the retargeted module bytes are published");
        assert_eq!(
            result
                .source_snapshot
                .module_id(leaf.file_id)
                .expect("retargeted module keeps its logical identity")
                .as_str(),
            "alias.rue"
        );
        assert!(result.read_manifest.iter().any(|entry| {
            entry.requested_path() == alias.to_string_lossy()
                && entry.canonical_path() == second_canonical.to_string_lossy()
        }));
    }

    #[cfg(unix)]
    #[test]
    fn retained_unchanged_import_symlink_preserves_source_identity() {
        let dir = TestDir::new("retained-unchanged-import-symlink");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("alias.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let target = dir.write("target.rue", "pub fn value() -> i32 { 1 }");
        let alias = dir.path.join("alias.rue");
        std::os::unix::fs::symlink(&target, &alias).unwrap();

        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let source_id = module_source_id(&result, "alias.rue");
        let canonical = fs::canonicalize(&target).unwrap();

        reload_from_filesystem(&mut result, None).unwrap();

        assert_eq!(module_source_id(&result, "alias.rue"), source_id);
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| { source.source.contains("pub fn value() -> i32 { 1 }") })
        );
        assert!(result.read_manifest.iter().any(|entry| {
            entry.requested_path() == alias.to_string_lossy()
                && entry.canonical_path() == canonical.to_string_lossy()
        }));
    }

    #[cfg(unix)]
    #[test]
    fn watch_inputs_detect_same_target_symlink_inode_replacement() {
        let dir = TestDir::new("watch-same-target-symlink-replacement");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("alias/leaf.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let target_dir = dir.path.join("target");
        let target = dir.write("target/leaf.rue", "pub fn value() -> i32 { 1 }");
        let alias = dir.path.join("alias");
        std::os::unix::fs::symlink(&target_dir, &alias).unwrap();
        let result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();
        let inputs = result.watch_inputs();
        assert!(!watch_inputs_changed(&inputs));

        let original_identity = physical_file_identity(&fs::symlink_metadata(&alias).unwrap());
        let replacement = dir.path.join("replacement-alias");
        std::os::unix::fs::symlink(&target_dir, &replacement).unwrap();
        let replacement_identity =
            physical_file_identity(&fs::symlink_metadata(&replacement).unwrap());
        assert_ne!(
            original_identity, replacement_identity,
            "the test must replace the directory symlink with a distinct inode"
        );
        fs::rename(&replacement, &alias).unwrap();

        assert_eq!(
            fs::canonicalize(alias.join("leaf.rue")).unwrap(),
            fs::canonicalize(&target).unwrap()
        );
        assert_eq!(
            fs::read(alias.join("leaf.rue")).unwrap(),
            fs::read(&target).unwrap()
        );
        assert!(
            watch_inputs_changed(&inputs),
            "a new symlink inode is a route change even when target and bytes are identical"
        );
    }

    #[cfg(unix)]
    #[test]
    fn retained_root_symlink_retarget_adopts_new_canonical_source() {
        let dir = TestDir::new("retained-root-symlink");
        let first = dir.write("first.rue", "fn main() -> i32 { 1 }");
        let second = dir.write("second.rue", "fn main() -> i32 { 2 }");
        let alias = dir.path.join("main.rue");
        std::os::unix::fs::symlink(&first, &alias).unwrap();

        let mut result = discover_and_load_imports(alias.to_str().unwrap(), None, None).unwrap();
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&second, &alias).unwrap();
        reload_from_filesystem(&mut result, None).unwrap();

        let second_canonical = fs::canonicalize(&second).unwrap();
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| { source.source.contains("fn main() -> i32 { 2 }") })
        );
        assert!(result.read_manifest.iter().any(|entry| {
            entry.requested_path() == alias.to_string_lossy()
                && entry.canonical_path() == second_canonical.to_string_lossy()
        }));
    }

    #[cfg(unix)]
    #[test]
    fn retained_project_symlink_retarget_into_std_fails_closed() {
        let dir = TestDir::new("retained-project-symlink-std-boundary");
        let std_dir = dir.path.join("std");
        fs::create_dir(&std_dir).unwrap();
        let project_dir = dir.path.join("project");
        fs::create_dir(&project_dir).unwrap();
        let first = project_dir.join("main.rue");
        fs::write(&first, "fn main() -> i32 { 1 }").unwrap();
        fs::write(std_dir.join("main.rue"), "fn main() -> i32 { 2 }").unwrap();
        let alias = dir.path.join("project-alias");
        std::os::unix::fs::symlink(&project_dir, &alias).unwrap();
        let std_root = fs::canonicalize(&std_dir).unwrap();
        let root = alias.join("main.rue");

        let mut result = discover_and_load_imports(root.to_str().unwrap(), None, Some(&std_root))
            .expect("the initial root is outside std");
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&std_dir, &alias).unwrap();

        let error = reload_from_filesystem(&mut result, None)
            .expect_err("a retained project retarget into std must fail closed");
        // The overlap policy belongs to discovery, so the retarget is refused
        // by the compiler's typed input error rather than a driver message.
        let SourceLoadError::Compiler { snapshot, errors } = error else {
            panic!("expected a typed compiler diagnostic, got {error:?}");
        };
        assert!(snapshot.is_none());
        let message = errors.iter().next().expect("one refusal").to_string();
        assert!(
            message.contains("project root")
                && message.contains("inside the configured standard-library root"),
            "unexpected refusal: {message}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn retained_broken_import_symlink_fails_closed_then_recovers() {
        let dir = TestDir::new("retained-broken-symlink");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("alias.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let target = dir.write("target.rue", "pub fn value() -> i32 { 1 }");
        let replacement = dir.write("replacement.rue", "pub fn value() -> i32 { 2 }");
        let alias = dir.path.join("alias.rue");
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        let mut result = discover_and_load_imports(main.to_str().unwrap(), None, None).unwrap();

        // Leave the requested alias in place but make its target disappear:
        // retained observation must not silently reuse the old canonical read.
        fs::remove_file(&target).unwrap();
        reload_from_filesystem(&mut result, None).unwrap();
        assert_eq!(
            result.revision.status(),
            ImportDiscoveryStatus::ClosedAttempted
        );
        assert!(
            result
                .revision
                .diagnostics()
                .to_string()
                .contains("alias.rue")
        );

        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&replacement, &alias).unwrap();
        reload_from_filesystem(&mut result, None).unwrap();
        assert!(
            result
                .source_snapshot
                .files()
                .any(|source| { source.source.contains("value() -> i32 { 2 }") })
        );
    }

    #[cfg(unix)]
    #[test]
    fn retained_import_symlink_retarget_respects_manifest_revocation() {
        let dir = TestDir::new("retained-manifest-symlink-revocation");
        let main = dir.write(
            "main.rue",
            r#"const leaf = @import("alias.rue"); fn main() -> i32 { leaf.value() }"#,
        );
        let first = dir.write("first.rue", "pub fn value() -> i32 { 1 }");
        let second = dir.write("second.rue", "pub fn value() -> i32 { 2 }");
        let alias = dir.path.join("alias.rue");
        std::os::unix::fs::symlink(&first, &alias).unwrap();
        let manifest_path = dir.write(
            "sources.manifest",
            "main.rue\nalias.rue\nfirst.rue\nsecond.rue\n",
        );
        let manifest = SourceManifest::load(manifest_path.to_str().unwrap()).unwrap();
        let mut result =
            discover_and_load_imports(main.to_str().unwrap(), Some(manifest), None).unwrap();

        // The alias remains the requested spelling, but the next manifest
        // revision no longer grants that spelling. This must take the normal
        // typed lexical-denial path instead of reusing the accepted first read.
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&second, &alias).unwrap();
        fs::write(&manifest_path, "main.rue\nfirst.rue\nsecond.rue\n").unwrap();

        match reload_from_filesystem(&mut result, None) {
            Err(SourceLoadError::Compiler {
                snapshot: Some(snapshot),
                errors,
            }) => {
                let diagnostics = errors.to_string();
                assert!(diagnostics.contains("source manifest"), "{diagnostics}");
                assert!(diagnostics.contains("alias.rue"), "{diagnostics}");
                assert!(
                    snapshot
                        .source_revision()
                        .modules()
                        .iter()
                        .all(|module| module.module.as_str() != "alias.rue")
                );
            }
            Err(other) => panic!("manifest revocation escaped typed diagnostics: {other:?}"),
            Ok(()) => panic!("manifest revocation reused a now-denied read"),
        }
    }

    #[test]
    fn rooted_std_discovery_does_not_read_unrelated_std_modules() {
        let project = TestDir::new("std-project");
        let stdlib = TestDir::new("std-library");
        let main = project.write(
            "main.rue",
            r#"const std = @import("std"); fn main() -> i32 { 0 }"#,
        );
        stdlib.write("_std.rue", r#"pub const math = @import("math.rue");"#);
        stdlib.write("math.rue", "pub fn answer() -> i32 { 42 }");
        let unrelated =
            fs::canonicalize(stdlib.write("unrelated.rue", "pub fn unused() -> i32 { 0 }"))
                .unwrap();
        let std_root = fs::canonicalize(&stdlib.path).unwrap();

        let result =
            discover_and_load_imports(main.to_str().unwrap(), None, Some(&std_root)).unwrap();
        // `std` and the `math.rue` it re-exports are two hops of one wave.
        assert_eq!(result.input_revision.frontier_round(), 1);
        assert_eq!(result.read_manifest.len(), 3);
        assert!(
            result
                .read_manifest
                .iter()
                .all(|entry| entry.canonical_path() != unrelated.to_string_lossy())
        );
    }

    /// RUE-991: a std root reached through a symlinked prefix is the same
    /// location as its canonical spelling, so its modules must classify as
    /// standard-library rather than as escaping their own root. This is the
    /// portable form of the macOS `/var` -> `/private/var` alias that a
    /// `mktemp -d` std bundle hits on every run.
    #[cfg(unix)]
    #[test]
    fn symlinked_std_root_classifies_as_standard_library() {
        let project = TestDir::new("aliased-std-project");
        let stdlib = TestDir::new("aliased-std-library");
        let main = project.write(
            "main.rue",
            r#"const std = @import("std"); fn main() -> i32 { 0 }"#,
        );
        stdlib.write("_std.rue", r#"pub const math = @import("math.rue");"#);
        stdlib.write("math.rue", "pub fn answer() -> i32 { 42 }");
        let canonical_root = fs::canonicalize(&stdlib.path).unwrap();
        let alias = stdlib.path.with_extension("alias");
        std::os::unix::fs::symlink(&canonical_root, &alias).unwrap();

        let result = discover_and_load_imports(main.to_str().unwrap(), None, Some(&alias))
            .expect("an aliased std root resolves to the same bundle as its canonical spelling");

        assert_eq!(result.read_manifest.len(), 3);
        let std_modules: Vec<_> = result
            .read_manifest
            .iter()
            .filter(|entry| entry.module().is_trusted_standard_library())
            .map(|entry| entry.module().as_str().to_owned())
            .collect();
        assert_eq!(
            std_modules,
            vec!["\0rue-std/_std.rue", "\0rue-std/math.rue"],
            "aliased std modules keep their root-relative standard-library identity"
        );
        assert_eq!(
            result.std_root.as_deref(),
            Some(canonical_root.as_path()),
            "the captured std root is canonicalized once for the whole epoch"
        );

        fs::remove_file(&alias).unwrap();
    }

    #[test]
    fn manifest_denial_remains_a_typed_fail_closed_diagnostic() {
        let project = TestDir::new("manifest-denial");
        let main = project.write(
            "main.rue",
            r#"const missing = @import("missing"); fn main() -> i32 { 0 }"#,
        );
        let manifest_path = project.write("sources.manifest", "main.rue\n");
        let manifest = SourceManifest::load(manifest_path.to_str().unwrap()).unwrap();
        match discover_and_load_imports(main.to_str().unwrap(), Some(manifest), None) {
            Err(SourceLoadError::Compiler { errors, .. }) => {
                let rendered = errors.to_string();
                assert!(rendered.contains("source manifest"), "{rendered}");
                assert!(rendered.contains("missing.rue"), "{rendered}");
            }
            Err(SourceLoadError::Message(message)) => {
                panic!("policy denial escaped typed diagnostics: {message}")
            }
            Err(SourceLoadError::Toolchain(error)) => {
                panic!("policy denial escaped as a toolchain error: {error}")
            }
            Err(SourceLoadError::HermeticDenial(error)) => {
                panic!("import policy denial escaped as a hermetic toolchain denial: {error}")
            }
            Err(SourceLoadError::Superseded) => {
                panic!("one-shot load supplies no supersession probe, so it can never supersede")
            }
            Ok(_) => panic!("policy denial unexpectedly closed successfully"),
        }
    }

    // ---- RUE-1112 reached-body trusted-toolchain acquisition proofs ------
    //
    // These drive the whole host flow the driver runs: the initial import-discovery
    // close, then the reached-body park/retry acquisition loop
    // (`acquire_reached_toolchain_modules`). For a freestanding zero-import program
    // the initial close is the root alone; whether std is read is then decided by
    // real reached-body semantic demand, not a lexical scan — so an unreachable
    // helper never forces a std read. The observable guarantees (which trusted
    // module is acquired, and how a missing/malformed/denied one is classified)
    // are what these tests pin.

    /// Run the full host flow for `root`: initial close, then the reached-body
    /// park/retry acquisition loop, exactly as `main` orders them.
    fn load_and_acquire(
        root: &Path,
        source_manifest: Option<SourceManifest>,
        std_root: Option<&Path>,
    ) -> Result<ImportDiscoveryResult, SourceLoadError> {
        let mut result =
            discover_and_load_imports(root.to_str().unwrap(), source_manifest, std_root)?;
        acquire_reached_toolchain_modules(&mut result, &CompileOptions::default())?;
        Ok(result)
    }

    fn contains_trusted_option(snapshot: &SourceSnapshot) -> bool {
        snapshot.source_revision().modules().iter().any(|revision| {
            revision.module.is_trusted_standard_library()
                && revision.module.as_str() == rue_compiler::OPTION_MODULE_LOGICAL_PATH
        })
    }

    const FALLIBLE_ROOT: &str = "fn main() -> i32 { let _ = @parse_i64(\"1\"); 0 }";
    const VALID_OPTION: &str = "pub fn Option(comptime T: type) -> type { enum { Some(T), None } }";
    const MALFORMED_OPTION: &str = "this is not a valid rue module @@@ ???";

    /// t4: a freestanding fallible-intrinsic program acquires the trusted std
    /// `Option` its reached body demands. The acquired successor carries the
    /// module present and classified trusted alongside the root, and the assembler
    /// retains an accepted-read PROVENANCE leaf for it (never an import-ledger
    /// entry). Acquisition succeeding means the reached-body demand is satisfied.
    #[test]
    fn t4_freestanding_fallible_program_acquires_trusted_option() {
        let project = TestDir::new("t4-project");
        let stdlib = TestDir::new("t4-std");
        let main = project.write("main.rue", FALLIBLE_ROOT);
        stdlib.write("option.rue", VALID_OPTION);
        let std_root = fs::canonicalize(&stdlib.path).unwrap();

        let result =
            load_and_acquire(&main, None, Some(&std_root)).expect("host satisfies the demand");

        // The acquired snapshot contains the trusted Option, added exactly once
        // alongside the root.
        assert_eq!(result.source_snapshot.source_revision().modules().len(), 2);
        assert!(contains_trusted_option(&result.source_snapshot));

        // Provenance: an accepted-read leaf for the trusted module (a provenance
        // leaf, NOT an import-ledger entry).
        assert!(
            result
                .read_manifest
                .iter()
                .any(|entry| entry.module().is_trusted_standard_library()
                    && entry.module().as_str() == rue_compiler::OPTION_MODULE_LOGICAL_PATH)
        );
    }

    // ---- RUE-1863 acquisition supersession proofs -----------------------
    //
    // These drive the same production host flow as the t-series above, with a
    // supersession probe installed. The invariant under test is transactional:
    // a superseded acquisition commits NOTHING — the committed snapshot,
    // manifest, revision, and assembler stay exactly as the last successful
    // close left them — while a probe that never trips leaves acquisition
    // byte-identical to the unprobed path.

    /// A probe that reports "superseded" only from its `trip_after`-th call,
    /// so a test can place the abort at an exact point in acquisition and
    /// assert how many checks ran.
    fn counting_probe(trip_after: usize) -> (impl Fn() -> bool, Rc<Cell<usize>>) {
        let checks = Rc::new(Cell::new(0));
        let counter = Rc::clone(&checks);
        let probe = move || {
            counter.set(counter.get() + 1);
            counter.get() > trip_after
        };
        (probe, checks)
    }

    /// A committed state with nothing acquired: the root module alone, and no
    /// trusted read in the manifest.
    fn assert_nothing_acquired(result: &mut ImportDiscoveryResult) {
        assert_eq!(
            result.source_snapshot.source_revision().modules().len(),
            1,
            "a superseded acquisition must not commit the demanded module"
        );
        assert!(!contains_trusted_option(&result.source_snapshot));
        assert!(
            !result
                .read_manifest
                .iter()
                .any(|entry| entry.module().is_trusted_standard_library()),
            "a superseded acquisition must not commit a trusted accepted read"
        );
        assert!(
            !result
                .assembler
                .accepted_read_manifest()
                .iter()
                .any(|entry| entry.module().is_trusted_standard_library()),
            "a superseded acquisition must leave the committed assembler unchanged"
        );
    }

    fn fallible_project(name: &str) -> (TestDir, TestDir, PathBuf, PathBuf) {
        let project = TestDir::new(&format!("{name}-project"));
        let stdlib = TestDir::new(&format!("{name}-std"));
        let main = project.write("main.rue", FALLIBLE_ROOT);
        stdlib.write("option.rue", VALID_OPTION);
        let std_root = fs::canonicalize(&stdlib.path).unwrap();
        (project, stdlib, main, std_root)
    }

    /// An edit landing while acquisition reads its demanded modules aborts the
    /// stale attempt promptly and commits nothing.
    #[test]
    fn superseded_acquisition_commits_no_partial_state() {
        let (_project, _stdlib, main, std_root) = fallible_project("supersede-mid");
        let mut result =
            discover_and_load_imports(main.to_str().unwrap(), None, Some(&std_root)).unwrap();
        // Trip on the very first check, before any demand read runs.
        let error = acquire_reached_toolchain_modules_superseding(
            &mut result,
            &CompileOptions::default(),
            Some(&|| true),
        )
        .expect_err("a superseded acquisition must abort");
        assert!(matches!(error, SourceLoadError::Superseded), "{error:?}");
        assert_nothing_acquired(&mut result);
    }

    /// RUE-2174: the request token is the cancellation the production loop
    /// observes. A token canceled before the first checkpoint aborts before
    /// any demand read and commits nothing; a live token over the same result
    /// then acquires the demanded module whole.
    #[test]
    fn canceled_acquisition_commits_no_partial_state_and_a_live_one_recovers() {
        let (_project, _stdlib, main, std_root) = fallible_project("cancel-token");
        let mut result =
            discover_and_load_imports(main.to_str().unwrap(), None, Some(&std_root)).unwrap();
        let canceled = CompilationCancellation::new();
        canceled.cancel();
        let error = acquire_reached_toolchain_modules_cancellable(
            &mut result,
            &CompileOptions::default(),
            &canceled,
        )
        .expect_err("a canceled acquisition must abort");
        assert!(matches!(error, SourceLoadError::Superseded), "{error:?}");
        assert_nothing_acquired(&mut result);

        acquire_reached_toolchain_modules_cancellable(
            &mut result,
            &CompileOptions::default(),
            &CompilationCancellation::new(),
        )
        .expect("a live acquisition succeeds after a canceled one");
        assert!(contains_trusted_option(&result.source_snapshot));
        assert_eq!(result.source_snapshot.source_revision().modules().len(), 2);
    }

    /// Whether the demanded trusted module is visible in each of the three
    /// places a committed round writes it.
    fn acquired_markers(result: &mut ImportDiscoveryResult) -> (bool, bool, bool) {
        let trusted = |manifest: &AcceptedReadManifest| {
            manifest
                .iter()
                .any(|entry| entry.module().is_trusted_standard_library())
        };
        (
            contains_trusted_option(&result.source_snapshot),
            trusted(&result.read_manifest),
            trusted(&result.assembler.accepted_read_manifest()),
        )
    }

    /// The abort holds at every point in the round — including after the demand
    /// reads, where the round has already published a successor to the session
    /// but has not reached its commit boundary. A round is all-or-nothing, so
    /// whatever the trip point, the committed state is coherent: the snapshot,
    /// the committed manifest, and the assembler either all carry the acquired
    /// module or none of them do. A round that already committed stays
    /// committed — that transaction closed before the abort.
    #[test]
    fn supersession_at_the_close_boundary_commits_no_partial_state() {
        let mut aborted_before_any_commit = 0;
        let mut aborted_after_a_commit = 0;
        let mut completed_past_last_check = false;
        for trip_after in 1..=64 {
            let (_project, _stdlib, main, std_root) =
                fallible_project(&format!("supersede-late-{trip_after}"));
            let mut result =
                discover_and_load_imports(main.to_str().unwrap(), None, Some(&std_root)).unwrap();
            let (probe, checks) = counting_probe(trip_after);
            let outcome = acquire_reached_toolchain_modules_superseding(
                &mut result,
                &CompileOptions::default(),
                Some(&probe),
            );
            let markers = acquired_markers(&mut result);
            let acquired = markers.0;
            assert_eq!(
                markers,
                (acquired, acquired, acquired),
                "trip after {trip_after} left a partially committed round"
            );
            assert_eq!(
                result.source_snapshot.source_revision().modules().len(),
                if acquired { 2 } else { 1 },
                "trip after {trip_after} left the snapshot inconsistent with its manifest"
            );
            match outcome {
                Err(SourceLoadError::Superseded) => {
                    assert!(checks.get() > trip_after);
                    if acquired {
                        aborted_after_a_commit += 1;
                    } else {
                        aborted_before_any_commit += 1;
                    }
                }
                // Past the last check the round runs to completion, and the
                // commit must be whole.
                Ok(()) => {
                    assert!(acquired, "a successful acquisition commits its module");
                    completed_past_last_check = true;
                }
                Err(other) => panic!("unexpected acquisition failure: {other:?}"),
            }
            if aborted_before_any_commit > 0
                && aborted_after_a_commit > 0
                && completed_past_last_check
            {
                break;
            }
        }
        // The sweep must actually exercise both abort positions, or it would
        // pass while only ever testing the easy one.
        assert!(aborted_before_any_commit > 0, "no abort landed mid-round");
        assert!(
            aborted_after_a_commit > 0,
            "no abort landed after a round committed"
        );
        assert!(
            completed_past_last_check,
            "the bounded sweep never passed the final supersession checkpoint"
        );
    }

    /// Repeated supersession never degrades the retained state, and the first
    /// unsuperseded acquisition still succeeds over the newest source.
    #[test]
    fn repeated_supersession_retains_state_and_recovers() {
        let (project, _stdlib, main, std_root) = fallible_project("supersede-retry");
        let mut result =
            discover_and_load_imports(main.to_str().unwrap(), None, Some(&std_root)).unwrap();
        for _ in 0..3 {
            let error = acquire_reached_toolchain_modules_superseding(
                &mut result,
                &CompileOptions::default(),
                Some(&|| true),
            )
            .expect_err("each attempt is superseded");
            assert!(matches!(error, SourceLoadError::Superseded), "{error:?}");
            assert_nothing_acquired(&mut result);
        }

        // The newest bytes reach the recovered acquisition: re-observe an
        // edited root the way the watch loop does, then acquire unsuperseded.
        project.write(
            "main.rue",
            "fn main() -> i32 { let _ = @parse_i64(\"2\"); 7 }",
        );
        reload_from_filesystem(&mut result, None).expect("re-observation succeeds");
        acquire_reached_toolchain_modules_superseding(
            &mut result,
            &CompileOptions::default(),
            Some(&|| false),
        )
        .expect("an unsuperseded acquisition succeeds after repeated aborts");
        assert!(contains_trusted_option(&result.source_snapshot));
        assert_eq!(result.source_snapshot.source_revision().modules().len(), 2);
    }

    /// Route drift in a newly reached trusted leaf is supersession, even when
    /// the caller's explicit probe stays quiet. The acquisition must not
    /// publish the stale environmental failure or any partial trusted state.
    #[test]
    fn superseding_acquisition_classifies_newly_reached_route_drift_as_superseded() {
        let project = TestDir::new("supersede-new-trusted-route-project");
        let stdlib = TestDir::new("supersede-new-trusted-route-std");
        let main = project.write("main.rue", READ_LINE_ROOT);
        let std_root = write_read_line_std(&stdlib);
        let strbuf = std_root.join("strbuf.rue");
        let mut result =
            discover_and_load_imports(main.to_str().unwrap(), None, Some(&std_root)).unwrap();

        let hook_fired = Rc::new(Cell::new(false));
        let hook_fired_from_stage = Rc::clone(&hook_fired);
        IMPORT_STAGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_| {
                if !hook_fired_from_stage.replace(true) {
                    fs::write(&strbuf, format!("{VALID_STRBUF}\n")).unwrap();
                }
            }));
        });
        let outcome = acquire_reached_toolchain_modules_superseding(
            &mut result,
            &CompileOptions::default(),
            Some(&|| false),
        );
        IMPORT_STAGE_HOOK.with(|hook| *hook.borrow_mut() = None);

        assert!(hook_fired.get(), "the test must drift the reached route");
        assert!(matches!(outcome, Err(SourceLoadError::Superseded)));
        assert_nothing_acquired(&mut result);

        acquire_reached_toolchain_modules_superseding(
            &mut result,
            &CompileOptions::default(),
            Some(&|| false),
        )
        .expect("a fresh acquisition succeeds after the drift is reobserved");
        assert_eq!(trusted_read_count(&result.read_manifest), 4);
    }

    /// A probe that never trips leaves acquisition identical to the unprobed
    /// production path, and cancellation observed only afterward leaves that
    /// successful commit coherent.
    #[test]
    fn quiet_probe_matches_the_unprobed_acquisition() {
        let (_probed_project, _probed_std, probed_main, probed_std_root) =
            fallible_project("supersede-quiet");
        let mut probed =
            discover_and_load_imports(probed_main.to_str().unwrap(), None, Some(&probed_std_root))
                .unwrap();
        acquire_reached_toolchain_modules_superseding(
            &mut probed,
            &CompileOptions::default(),
            Some(&|| false),
        )
        .expect("a quiet probe never aborts");

        let (_plain_project, _plain_std, plain_main, plain_std_root) =
            fallible_project("supersede-plain");
        let mut plain =
            discover_and_load_imports(plain_main.to_str().unwrap(), None, Some(&plain_std_root))
                .unwrap();
        acquire_reached_toolchain_modules(&mut plain, &CompileOptions::default())
            .expect("the unprobed path succeeds");

        assert_eq!(
            probed.source_snapshot.source_revision().modules().len(),
            plain.source_snapshot.source_revision().modules().len(),
        );
        assert!(contains_trusted_option(&probed.source_snapshot));
        assert_eq!(
            probed
                .read_manifest
                .iter()
                .filter(|entry| entry.module().is_trusted_standard_library())
                .count(),
            plain
                .read_manifest
                .iter()
                .filter(|entry| entry.module().is_trusted_standard_library())
                .count(),
        );

        // A cancellation observed after the commit boundary does not unwind
        // the successful commit: the acquired state stands.
        assert!(contains_trusted_option(&probed.source_snapshot));
    }

    /// t1: a freestanding program with NO reached fallible intrinsic performs
    /// zero std reads and is untouched — even when the std path's option.rue is
    /// deliberately malformed. Unrelated programs never observe it.
    #[test]
    fn t1_no_fallible_intrinsic_never_reads_malformed_std() {
        let project = TestDir::new("t1-project");
        let stdlib = TestDir::new("t1-std");
        let main = project.write("main.rue", "fn main() -> i32 { let x = 1 + 2; x }");
        // Deliberately malformed; it must never be read.
        stdlib.write("option.rue", MALFORMED_OPTION);
        let std_root = fs::canonicalize(&stdlib.path).unwrap();

        let result = load_and_acquire(&main, None, Some(&std_root))
            .expect("a program with no reached demand never touches std");

        // No std read happened: only the root module, no trusted module, and no
        // trusted leaf in the accepted-read manifest.
        assert_eq!(result.source_snapshot.source_revision().modules().len(), 1);
        assert!(!contains_trusted_option(&result.source_snapshot));
        assert!(
            !result
                .read_manifest
                .iter()
                .any(|entry| entry.module().is_trusted_standard_library())
        );
    }

    /// t5: a reached-body demand for an UNREACHABLE fallible intrinsic is never
    /// raised — a helper that mentions `@parse_i64` but is never called forces no
    /// std read even when std is malformed on disk. This is the reachability win
    /// the semantic-driven park has over a lexical scan.
    #[test]
    fn t5_unreachable_fallible_helper_never_reads_malformed_std() {
        let project = TestDir::new("t5-project");
        let stdlib = TestDir::new("t5-std");
        let main = project.write(
            "main.rue",
            "fn helper() -> i32 { let _ = @parse_i64(\"1\"); 0 }\n\
             fn main() -> i32 { 0 }",
        );
        // Malformed; it must never be read because `helper` is never reached.
        stdlib.write("option.rue", MALFORMED_OPTION);
        let std_root = fs::canonicalize(&stdlib.path).unwrap();

        let result = load_and_acquire(&main, None, Some(&std_root))
            .expect("an unreachable fallible helper raises no demand and reads no std");
        assert!(!contains_trusted_option(&result.source_snapshot));
        assert!(
            !result
                .read_manifest
                .iter()
                .any(|entry| entry.module().is_trusted_standard_library())
        );
    }

    /// Toolchain-integrity arm: a reached fallible intrinsic with a MISSING std
    /// option.rue yields the deterministic environmental error.
    #[test]
    fn toolchain_integrity_missing_std_option_is_environmental_error() {
        let project = TestDir::new("integrity-missing-project");
        let stdlib = TestDir::new("integrity-missing-std");
        let main = project.write("main.rue", FALLIBLE_ROOT);
        // No option.rue written under std_root.
        let std_root = fs::canonicalize(&stdlib.path).unwrap();

        let error = load_and_acquire(&main, None, Some(&std_root))
            .expect_err("a missing trusted module is a toolchain-integrity error");
        assert!(
            matches!(
                error,
                SourceLoadError::Toolchain(ToolchainIntegrityError::Missing { .. })
            ),
            "expected Missing, got {error:?}"
        );
        let rendered = error_display(&error);
        assert!(rendered.contains("Toolchain integrity error"), "{rendered}");
        assert!(rendered.contains("broken"), "{rendered}");
    }

    /// Toolchain-integrity arm: a reached fallible intrinsic with a MALFORMED std
    /// option.rue yields the deterministic environmental error. A malformed
    /// trusted module fails to parse at the same-generation re-close (the only new
    /// module there is the one just acquired), so it is classified as a broken
    /// installation, not a program error.
    #[test]
    fn toolchain_integrity_malformed_std_option_is_environmental_error() {
        let project = TestDir::new("integrity-malformed-project");
        let stdlib = TestDir::new("integrity-malformed-std");
        let main = project.write("main.rue", FALLIBLE_ROOT);
        stdlib.write("option.rue", MALFORMED_OPTION);
        let std_root = fs::canonicalize(&stdlib.path).unwrap();

        let error = load_and_acquire(&main, None, Some(&std_root))
            .expect_err("a malformed trusted module is a toolchain-integrity error");
        assert!(
            matches!(
                error,
                SourceLoadError::Toolchain(ToolchainIntegrityError::Malformed { .. })
            ),
            "expected Malformed, got {error:?}"
        );
        assert!(error_display(&error).contains("malformed"), "{error:?}");
    }

    /// Toolchain-integrity arm: a reached fallible intrinsic with NO std root
    /// configured cannot resolve the demand at all.
    #[test]
    fn toolchain_integrity_absent_std_root_is_environmental_error() {
        let project = TestDir::new("integrity-nostd-project");
        let main = project.write("main.rue", FALLIBLE_ROOT);

        let error =
            load_and_acquire(&main, None, None).expect_err("no std root cannot satisfy the demand");
        assert!(
            matches!(
                error,
                SourceLoadError::Toolchain(ToolchainIntegrityError::StdRootUnavailable { .. })
            ),
            "expected StdRootUnavailable, got {error:?}"
        );
    }

    /// Render a `SourceLoadError`'s environmental/hermetic message for assertions.
    fn error_display(error: &SourceLoadError) -> String {
        match error {
            SourceLoadError::Toolchain(error) => error.to_string(),
            SourceLoadError::HermeticDenial(error) => error.to_string(),
            SourceLoadError::Message(message) => message.clone(),
            SourceLoadError::Compiler { errors, .. } => errors.to_string(),
            SourceLoadError::Superseded => {
                panic!("these fixtures supply no supersession probe, so loads never supersede")
            }
        }
    }

    /// Load a `SourceManifest` from a written manifest file whose entries are the
    /// given absolute paths (one per line).
    fn manifest_allowing(project: &TestDir, entries: &[&Path]) -> SourceManifest {
        let body = entries
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        let manifest_path = project.write("sources.manifest", &format!("{body}\n"));
        SourceManifest::load(manifest_path.to_str().unwrap()).unwrap()
    }

    /// Manifest authority: a std path the manifest does not declare is DENIED
    /// before any filesystem probe. The option.rue on disk is deliberately
    /// malformed; if acquisition read it the error would be `Malformed`, so a
    /// hermetic-denial result proves the read never happened.
    #[test]
    fn b4_manifest_denied_std_module_is_hermetic_denial_without_probe() {
        let project = TestDir::new("b4-denied-project");
        let stdlib = TestDir::new("b4-denied-std");
        let main = project.write("main.rue", FALLIBLE_ROOT);
        stdlib.write("option.rue", MALFORMED_OPTION);
        let std_root = fs::canonicalize(&stdlib.path).unwrap();
        // The manifest authorizes only the root source, not the std module.
        let root_canonical = fs::canonicalize(&main).unwrap();
        let manifest = manifest_allowing(&project, &[&root_canonical]);

        let error = load_and_acquire(&main, Some(manifest), Some(&std_root))
            .expect_err("a manifest-denied std module cannot be acquired");
        assert!(
            matches!(error, SourceLoadError::HermeticDenial(_)),
            "expected a hermetic denial (never probed), got {error:?}"
        );
        assert!(
            error_display(&error).contains("hermetic build configuration"),
            "{error:?}"
        );
    }

    /// ADR-0078: under a source manifest an undeclared vendored
    /// `{root}/std/_std.rue` is SKIPPED, and `std` resolves to the declared
    /// toolchain facade.
    ///
    /// Hermetic denial is lexical and takes no probe, so the compiler cannot
    /// distinguish "absent" from "present but undeclared". Treating the denial
    /// as conclusive would fail every hermetic build whose program does not
    /// vendor std — the vendored candidate is probed first and denied even
    /// when nothing is there. The manifest is therefore the authority on which
    /// std is in the build: declare the vendored copy and it wins (that arm is
    /// covered by the CLI deps cases), omit it and the declared toolchain std
    /// resolves.
    #[test]
    fn undeclared_vendored_std_is_skipped_for_the_declared_toolchain_std() {
        let project = TestDir::new("vendored-skipped-project");
        let stdlib = TestDir::new("vendored-skipped-std");
        let main = project.write(
            "main.rue",
            "const s = @import(\"std\"); fn main() -> i32 { 0 }",
        );
        project.write("std/_std.rue", "pub fn vendored() -> i32 { 21 }");
        let env_std = stdlib.write("_std.rue", "pub fn env_std() -> i32 { 1 }");
        let std_root = fs::canonicalize(&stdlib.path).unwrap();
        let root_canonical = fs::canonicalize(&main).unwrap();
        let env_canonical = fs::canonicalize(&env_std).unwrap();
        let manifest = manifest_allowing(&project, &[&root_canonical, &env_canonical]);

        let result = load_and_acquire(&main, Some(manifest), Some(&std_root))
            .expect("the undeclared vendored candidate is skipped, not conclusive");
        assert!(
            result
                .read_manifest
                .iter()
                .any(|entry| entry.module().as_str().starts_with("\0rue-std/")),
            "std must resolve to the declared toolchain facade"
        );
        assert!(
            !result
                .read_manifest
                .iter()
                .any(|entry| entry.module().as_str() == "std/_std.rue"),
            "the undeclared vendored candidate must never be read"
        );
    }

    /// CLI classification: a hermetic denial is presented as a distinct
    /// build-configuration failure, NOT as toolchain corruption. The two error
    /// classes carry disjoint labels ("Hermetic build configuration error" vs
    /// "Toolchain integrity error") and disjoint remedies, so the CLI never tells
    /// a user their toolchain is broken when the sandbox policy denied the read.
    #[test]
    fn b4_hermetic_denial_label_is_distinct_from_toolchain_corruption() {
        let project = TestDir::new("b4-label-project");
        let stdlib = TestDir::new("b4-label-std");
        let main = project.write("main.rue", FALLIBLE_ROOT);
        // Malformed on disk: if acquisition read it the class would be Toolchain
        // corruption. The manifest denies it, so the class must be Hermetic.
        stdlib.write("option.rue", MALFORMED_OPTION);
        let std_root = fs::canonicalize(&stdlib.path).unwrap();
        let root_canonical = fs::canonicalize(&main).unwrap();
        let manifest = manifest_allowing(&project, &[&root_canonical]);

        let denied = load_and_acquire(&main, Some(manifest), Some(&std_root))
            .expect_err("a manifest-denied std module is a hermetic denial");

        // Distinct outer classification.
        let SourceLoadError::HermeticDenial(hermetic) = &denied else {
            panic!(
                "a manifest denial must classify as SourceLoadError::HermeticDenial: {denied:?}"
            );
        };
        let hermetic_message = hermetic.to_string();
        assert!(
            hermetic_message.contains("Hermetic build configuration error"),
            "the hermetic denial must carry its own label: {hermetic_message}",
        );
        assert!(
            hermetic_message.contains("adjust the source manifest"),
            "the hermetic denial must point at the manifest remedy: {hermetic_message}",
        );
        assert!(
            !hermetic_message.contains("Toolchain integrity error"),
            "the hermetic denial must NOT be presented as toolchain corruption: {hermetic_message}",
        );
        assert!(
            !hermetic_message.contains("broken toolchain installation"),
            "the hermetic denial must NOT claim a broken installation: {hermetic_message}",
        );
        // The module is named as a program spells it, never by the synthetic
        // NUL-prefixed identity that keys it inside the compiler (RUE-2192).
        assert!(
            hermetic_message.contains("module 'std.option'"),
            "the hermetic denial names the module for a person: {hermetic_message}",
        );
        assert!(
            !hermetic_message.contains('\0') && !hermetic_message.contains("rue-std/"),
            "no synthetic identity may leak: {hermetic_message:?}",
        );

        // The genuine toolchain-corruption class keeps the opposite label, so the
        // two are provably disjoint at the CLI boundary.
        let corruption = ToolchainIntegrityError::Missing {
            logical_path: rue_compiler::OPTION_MODULE_LOGICAL_PATH.to_owned(),
            path: std_root.join("option.rue"),
        }
        .to_string();
        assert!(
            corruption.contains("Toolchain integrity error")
                && !corruption.contains("Hermetic build configuration error"),
            "toolchain corruption must keep its distinct label: {corruption}",
        );
        assert!(
            corruption.contains("module 'std.option' is missing from the toolchain at '")
                && corruption.contains("option.rue'"),
            "the missing module is named for a person and its path as observed: {corruption}",
        );
        assert!(
            !corruption.contains('\0') && !corruption.contains("rue-std/"),
            "no synthetic identity may leak: {corruption:?}",
        );
    }

    /// Every driver-owned toolchain message names the trusted module the way
    /// a program spells it, `std` for the facade and `std.<name>` otherwise,
    /// and none carries the synthetic NUL-prefixed identity (RUE-2192).
    #[test]
    fn toolchain_messages_name_trusted_modules_as_programs_spell_them() {
        let facade = format!(
            "{}_std.rue",
            rue_compiler::TRUSTED_STANDARD_LIBRARY_NAMESPACE
        );
        let nested = format!(
            "{}math/float.rue",
            rue_compiler::TRUSTED_STANDARD_LIBRARY_NAMESPACE
        );
        let option = rue_compiler::OPTION_MODULE_LOGICAL_PATH.to_owned();
        let messages = [
            ToolchainIntegrityError::StdRootUnavailable {
                logical_path: option.clone(),
            }
            .to_string(),
            ToolchainIntegrityError::Missing {
                logical_path: facade,
                path: PathBuf::from("/sdk/_std.rue"),
            }
            .to_string(),
            ToolchainIntegrityError::Unreadable {
                logical_path: nested,
                path: PathBuf::from("/sdk/math/float.rue"),
                reason: "permission denied".into(),
            }
            .to_string(),
            ToolchainIntegrityError::Malformed {
                logical_path: option.clone(),
                path: PathBuf::from("/sdk/option.rue"),
                errors: CompileErrors::default(),
            }
            .to_string(),
            ToolchainIntegrityError::UnsatisfiedAfterPublish {
                logical_path: option.clone(),
            }
            .to_string(),
            HermeticDenialError {
                logical_path: option,
                path: PathBuf::from("/sdk/option.rue"),
                reason: "not declared by the source manifest".into(),
                route_only: false,
            }
            .to_string(),
        ];
        assert!(
            messages[0].contains("module 'std.option'"),
            "{}",
            messages[0]
        );
        assert!(
            messages[1].contains("module 'std' is missing"),
            "{}",
            messages[1]
        );
        assert!(
            messages[2].contains("module 'std.math.float' at '/sdk/math/float.rue'"),
            "{}",
            messages[2]
        );
        assert!(
            messages[3].contains("module 'std.option' at '/sdk/option.rue'"),
            "{}",
            messages[3]
        );
        assert!(
            messages[4].contains("module 'std.option' was read"),
            "{}",
            messages[4]
        );
        assert!(
            messages[5].contains("module 'std.option' at '/sdk/option.rue'"),
            "{}",
            messages[5]
        );
        for message in &messages {
            assert!(
                !message.contains('\0') && !message.contains("rue-std/"),
                "no synthetic identity may leak: {message:?}"
            );
        }
    }

    /// Manifest authority: when the manifest declares AND allows the canonical
    /// std module, acquisition proceeds exactly as an unrestricted read would.
    #[test]
    fn b4_manifest_allowed_std_module_acquires() {
        let project = TestDir::new("b4-allowed-project");
        let stdlib = TestDir::new("b4-allowed-std");
        let main = project.write("main.rue", FALLIBLE_ROOT);
        let option = stdlib.write("option.rue", VALID_OPTION);
        let std_root = fs::canonicalize(&stdlib.path).unwrap();
        let root_canonical = fs::canonicalize(&main).unwrap();
        let option_canonical = fs::canonicalize(&option).unwrap();
        let manifest = manifest_allowing(&project, &[&root_canonical, &option_canonical]);

        let result = load_and_acquire(&main, Some(manifest), Some(&std_root))
            .expect("a manifest-allowed std module is acquired");
        assert!(contains_trusted_option(&result.source_snapshot));
    }

    /// Canonical containment: a std module that is a symlink escaping the std
    /// root is rejected as a hermetic denial. Trusted classification must never
    /// be granted to a file outside the toolchain, even one reachable through a
    /// symlink named `option.rue` under the std root.
    #[test]
    #[cfg(unix)]
    fn b4_symlink_escape_from_std_root_is_hermetic_denial() {
        let project = TestDir::new("b4-escape-project");
        let stdlib = TestDir::new("b4-escape-std");
        let main = project.write("main.rue", FALLIBLE_ROOT);
        // A perfectly valid Option module, but OUTSIDE the std root.
        let outside = project.write("escape_option.rue", VALID_OPTION);
        let outside_canonical = fs::canonicalize(&outside).unwrap();
        // `std_root/option.rue` is a symlink pointing at the outside file.
        let link = stdlib.path.join("option.rue");
        std::os::unix::fs::symlink(&outside_canonical, &link).unwrap();
        let std_root = fs::canonicalize(&stdlib.path).unwrap();

        let error = load_and_acquire(&main, None, Some(&std_root))
            .expect_err("a symlink escaping the std root cannot be trusted");
        assert!(
            matches!(error, SourceLoadError::HermeticDenial(_)),
            "expected a hermetic denial for the escape, got {error:?}"
        );
        assert!(
            error_display(&error).contains("outside the standard-library root"),
            "{error:?}"
        );
    }

    // ---- RUE-1112 leaf-only re-close acquisition proofs ------------------
    //
    // `@read_line` demands the trusted std `Option` and `StrBuf`. The real
    // `StrBuf` module imports `option.rue`, `arraybuf.rue`, and `rawbuf.rue`, and
    // `arraybuf.rue` imports `option.rue` and `rawbuf.rue`, so satisfying the
    // demand reads four trusted leaves in total. These tests build that exact
    // import shape with `TestDir` and pin that the re-close discovers it by
    // rooting ONLY in the newly appended leaves — never re-rooting the project's
    // pre-existing imports — and that a broken transitive leaf is attributed to
    // itself.

    /// A root whose reached body hits `@read_line`, demanding Option + StrBuf.
    const READ_LINE_ROOT: &str = "fn main() -> i32 { let _ = @read_line(); 0 }";
    const VALID_RAWBUF: &str = "pub struct RawBuf { cap: u64, }";
    const VALID_ARRAYBUF: &str = "const option = @import(\"option.rue\");\n\
         const rawbuf = @import(\"rawbuf.rue\");\n\
         pub struct ArrayBuf { len: u64, }";
    const VALID_STRBUF: &str = "const option = @import(\"option.rue\");\n\
         const arraybuf = @import(\"arraybuf.rue\");\n\
         const rawbuf = @import(\"rawbuf.rue\");\n\
         pub struct StrBuf { len: u64, }";

    /// Write the trusted std tree with the real `@read_line` topology: `strbuf`
    /// imports `option`/`arraybuf`/`rawbuf`, `arraybuf` imports `option`/`rawbuf`.
    /// Returns the canonicalized std root.
    fn write_read_line_std(stdlib: &TestDir) -> PathBuf {
        stdlib.write("option.rue", VALID_OPTION);
        stdlib.write("rawbuf.rue", VALID_RAWBUF);
        stdlib.write("arraybuf.rue", VALID_ARRAYBUF);
        stdlib.write("strbuf.rue", VALID_STRBUF);
        fs::canonicalize(&stdlib.path).unwrap()
    }

    /// Number of trusted std leaves in an accepted-read manifest.
    fn trusted_read_count(manifest: &AcceptedReadManifest) -> usize {
        manifest
            .iter()
            .filter(|entry| entry.module().is_trusted_standard_library())
            .count()
    }

    /// Number of ordinary (non-trusted) reads in an accepted-read manifest.
    fn project_read_count(manifest: &AcceptedReadManifest) -> usize {
        manifest
            .iter()
            .filter(|entry| !entry.module().is_trusted_standard_library())
            .count()
    }

    /// The re-close that acquires `@read_line`'s trusted leaves roots its demand
    /// frontier ONLY in the newly appended leaves and the transitive helpers they
    /// import — never in the project's pre-existing imports. Proven by driving two
    /// projects whose predecessor import topologies differ sharply (one with no
    /// project imports, one with several project modules importing each other) and
    /// asserting the re-close's frontier-root count is IDENTICAL, while the
    /// initial close's frontier-root count differs (it is topology-sensitive). The
    /// four trusted leaves are each read exactly once and no predecessor import is
    /// re-read.
    /// The four predecessor-sensitive work counters instrumented at each import
    /// discovery layer: host frontier roots, plan-group construction, close-time
    /// `ResolveImport` projection dispatch, and canonical graph reduction.
    #[derive(Clone, Copy)]
    struct ImportWorkProfile {
        frontier_roots: u64,
        plan_groups: u64,
        resolve_dispatched: u64,
        records_reduced: u64,
        full_leaves_published: u64,
        overlay_leaves_published: u64,
        ledger_entries_cloned: u64,
        source_entries_compared: u64,
        read_entries_compared: u64,
        snapshot_sources_rebuilt: u64,
        snapshot_sources_appended: u64,
        manifest_entries_rebuilt: u64,
        manifest_entries_appended: u64,
        parse_sources_materialized: u64,
        parse_key_entries_compared: u64,
        parse_modules_dispatched: u64,
        parse_invalidation_entries_compared: u64,
        frontend_invalidations: u64,
    }

    fn import_work_profile(result: &ImportDiscoveryResult) -> ImportWorkProfile {
        ImportWorkProfile {
            frontier_roots: import_frontier_roots_requested(&result.session),
            plan_groups: import_plan_groups_constructed(&result.session),
            resolve_dispatched: exact_import_groups_dispatched(&result.session),
            records_reduced: import_close_records_reduced(&result.session),
            full_leaves_published: import_view_full_leaves_published(&result.session),
            overlay_leaves_published: import_view_overlay_leaves_published(&result.session),
            ledger_entries_cloned: import_view_ledger_entries_cloned(&result.session),
            source_entries_compared: import_view_source_entries_compared(&result.session),
            read_entries_compared: import_view_read_entries_compared(&result.session),
            snapshot_sources_rebuilt: result.assembler.snapshot_sources_rebuilt(),
            snapshot_sources_appended: result.assembler.snapshot_sources_appended(),
            manifest_entries_rebuilt: result.assembler.manifest_entries_rebuilt(),
            manifest_entries_appended: result.assembler.manifest_entries_appended(),
            parse_sources_materialized: parse_sources_materialized(&result.session),
            parse_key_entries_compared: parse_key_entries_compared(&result.session),
            parse_modules_dispatched: parse_modules_dispatched(&result.session),
            parse_invalidation_entries_compared: parse_invalidation_entries_compared(
                &result.session,
            ),
            frontend_invalidations: frontend_query_invalidations(&result.session),
        }
    }

    /// The result of driving one project through acquisition, with the per-layer
    /// re-close work delta and the graph record-sharing witnesses before and after
    /// acquisition.
    struct Acquired {
        result: ImportDiscoveryResult,
        initial: ImportWorkProfile,
        reclose: ImportWorkProfile,
        /// Structural-sharing witnesses `[graph_records, plan_groups,
        /// resolution_modules]`, each `(predecessor_segment_address, delta_len)`,
        /// for the committed discovery before acquisition (the flat initial close)
        /// and after (the shared successor).
        sharing_before: Option<[(usize, usize); 3]>,
        sharing_after: Option<[(usize, usize); 3]>,
    }

    /// The work each layer performed during acquisition (the re-close delta),
    /// isolated from the initial close by differencing, plus the structural-sharing
    /// witnesses.
    fn acquisition_work(root: &Path, std_root: &Path) -> Acquired {
        let mut result =
            discover_and_load_imports(root.to_str().unwrap(), None, Some(std_root)).unwrap();
        let initial = import_work_profile(&result);
        let sharing_before = committed_successor_sharing(&result.session);
        acquire_reached_toolchain_modules(&mut result, &CompileOptions::default())
            .expect("the project acquires its trusted leaves");
        let after = import_work_profile(&result);
        let sharing_after = committed_successor_sharing(&result.session);
        let reclose = ImportWorkProfile {
            frontier_roots: after.frontier_roots - initial.frontier_roots,
            plan_groups: after.plan_groups - initial.plan_groups,
            resolve_dispatched: after.resolve_dispatched - initial.resolve_dispatched,
            records_reduced: after.records_reduced - initial.records_reduced,
            full_leaves_published: after.full_leaves_published - initial.full_leaves_published,
            overlay_leaves_published: after.overlay_leaves_published
                - initial.overlay_leaves_published,
            ledger_entries_cloned: after.ledger_entries_cloned - initial.ledger_entries_cloned,
            source_entries_compared: after.source_entries_compared
                - initial.source_entries_compared,
            read_entries_compared: after.read_entries_compared - initial.read_entries_compared,
            snapshot_sources_rebuilt: after.snapshot_sources_rebuilt
                - initial.snapshot_sources_rebuilt,
            snapshot_sources_appended: after.snapshot_sources_appended
                - initial.snapshot_sources_appended,
            manifest_entries_rebuilt: after.manifest_entries_rebuilt
                - initial.manifest_entries_rebuilt,
            manifest_entries_appended: after.manifest_entries_appended
                - initial.manifest_entries_appended,
            parse_sources_materialized: after.parse_sources_materialized
                - initial.parse_sources_materialized,
            parse_key_entries_compared: after.parse_key_entries_compared
                - initial.parse_key_entries_compared,
            parse_modules_dispatched: after.parse_modules_dispatched
                - initial.parse_modules_dispatched,
            parse_invalidation_entries_compared: after.parse_invalidation_entries_compared
                - initial.parse_invalidation_entries_compared,
            frontend_invalidations: after.frontend_invalidations - initial.frontend_invalidations,
        };
        Acquired {
            result,
            initial,
            reclose,
            sharing_before,
            sharing_after,
        }
    }

    #[test]
    fn read_line_reclose_roots_only_new_leaves_independent_of_project_topology() {
        // Small project: the root has no project imports at all.
        let small_project = TestDir::new("leaf-small-project");
        let small_stdlib = TestDir::new("leaf-small-std");
        let small_main = small_project.write("main.rue", READ_LINE_ROOT);
        let small_std_root = write_read_line_std(&small_stdlib);
        let small_acq = acquisition_work(&small_main, &small_std_root);
        let (small, small_initial, small_reclose) =
            (&small_acq.result, small_acq.initial, small_acq.reclose);

        // Big project: several project modules importing each other, so the
        // initial close does much more work at every layer.
        let big_project = TestDir::new("leaf-big-project");
        let big_stdlib = TestDir::new("leaf-big-std");
        big_project.write("c.rue", "pub fn cv() -> i32 { 3 }");
        big_project.write(
            "b.rue",
            "const c = @import(\"c.rue\"); pub fn bv() -> i32 { 2 }",
        );
        big_project.write(
            "a.rue",
            "const b = @import(\"b.rue\");\nconst c = @import(\"c.rue\");\npub fn av() -> i32 { 1 }",
        );
        let big_main = big_project.write(
            "main.rue",
            "const a = @import(\"a.rue\");\nconst b = @import(\"b.rue\");\n\
             fn main() -> i32 { let _ = @read_line(); 0 }",
        );
        let big_std_root = write_read_line_std(&big_stdlib);
        let big_acq = acquisition_work(&big_main, &big_std_root);
        let (big, big_initial, big_reclose) = (&big_acq.result, big_acq.initial, big_acq.reclose);

        // Both acquire the demanded Option and StrBuf.
        assert!(contains_trusted_option(&small.source_snapshot));
        assert!(contains_trusted_option(&big.source_snapshot));

        // The INITIAL close is topology-sensitive at every layer: the big project
        // roots, constructs, projects, and reduces strictly more than the
        // import-free small project. (The small project has no project imports, so
        // its initial frontier roots and dispatch are zero.)
        assert_eq!(small_initial.frontier_roots, 0);
        assert!(
            big_initial.frontier_roots > small_initial.frontier_roots,
            "initial frontier roots must scale with the predecessor topology: big={} small={}",
            big_initial.frontier_roots,
            small_initial.frontier_roots
        );
        assert!(
            big_initial.plan_groups > small_initial.plan_groups,
            "initial plan-group construction must scale with the predecessor topology: big={} small={}",
            big_initial.plan_groups,
            small_initial.plan_groups
        );
        assert!(
            big_initial.resolve_dispatched > small_initial.resolve_dispatched,
            "initial ResolveImport dispatch must scale with the predecessor topology: big={} small={}",
            big_initial.resolve_dispatched,
            small_initial.resolve_dispatched
        );
        assert!(
            big_initial.records_reduced > small_initial.records_reduced,
            "initial graph reduction must scale with the predecessor topology: big={} small={}",
            big_initial.records_reduced,
            small_initial.records_reduced
        );

        // The RE-CLOSE is topology-INDEPENDENT at EVERY layer: it roots,
        // constructs, projects, and reduces only the newly appended leaves and the
        // transitive helpers discovered from them, so every counter's acquisition
        // delta is identical across the two sharply different predecessor graphs.
        assert_eq!(
            small_reclose.frontier_roots, big_reclose.frontier_roots,
            "re-close frontier roots must not depend on the predecessor topology: small={} big={}",
            small_reclose.frontier_roots, big_reclose.frontier_roots
        );
        assert_eq!(
            small_reclose.plan_groups, big_reclose.plan_groups,
            "re-close plan-group construction must not depend on the predecessor topology: small={} big={}",
            small_reclose.plan_groups, big_reclose.plan_groups
        );
        assert_eq!(
            small_reclose.resolve_dispatched, big_reclose.resolve_dispatched,
            "re-close ResolveImport dispatch must not depend on the predecessor topology: small={} big={}",
            small_reclose.resolve_dispatched, big_reclose.resolve_dispatched
        );
        assert_eq!(
            small_reclose.records_reduced, big_reclose.records_reduced,
            "re-close graph reduction must not depend on the predecessor topology: small={} big={}",
            small_reclose.records_reduced, big_reclose.records_reduced
        );
        // PUBLICATION is O(delta) too: acquisition publishes ONLY through the
        // sparse successor overlay (zero complete-path leaves), and the overlay
        // leaf count — the new leaves' sources/provenance/observations plus the
        // re-stamped aggregate topology — is identical across the two predecessor
        // topologies. Predecessor leaves are structurally inherited, never
        // rehashed, revalidated, or republished.
        assert_eq!(
            small_reclose.full_leaves_published, 0,
            "acquisition must never publish through the complete path"
        );
        assert_eq!(
            big_reclose.full_leaves_published, 0,
            "acquisition must never publish through the complete path"
        );
        assert_eq!(
            small_reclose.overlay_leaves_published, big_reclose.overlay_leaves_published,
            "re-close overlay publication must not depend on the predecessor topology: small={} big={}",
            small_reclose.overlay_leaves_published, big_reclose.overlay_leaves_published
        );
        // The persistent ledger deep-copies only per-step recorded deltas on
        // clone (frozen predecessor segments are shared by Arc), so the
        // acquisition's total deep-copied observation count is identical across
        // the two predecessor topologies.
        assert_eq!(
            small_reclose.ledger_entries_cloned, big_reclose.ledger_entries_cloned,
            "re-close ledger cloning must not depend on the predecessor topology: small={} big={}",
            small_reclose.ledger_entries_cloned, big_reclose.ledger_entries_cloned
        );
        // The assembler seam is O(delta): once a lineage's first snapshot exists,
        // every successor snapshot is an extension appending only the newly read
        // sources — never a rebuild of all prior modules — so acquisition
        // materializes ZERO full-path sources and a topology-independent appended
        // count. The publication's source additions likewise flow from structural
        // authority (successor segments sharing the parent view by Arc identity),
        // so its fallback comparison path never touches a predecessor entry.
        assert_eq!(
            small_reclose.snapshot_sources_rebuilt, 0,
            "acquisition must never rebuild a full snapshot"
        );
        assert_eq!(
            big_reclose.snapshot_sources_rebuilt, 0,
            "acquisition must never rebuild a full snapshot"
        );
        assert_eq!(
            small_reclose.snapshot_sources_appended, big_reclose.snapshot_sources_appended,
            "snapshot extension must not depend on the predecessor topology: small={} big={}",
            small_reclose.snapshot_sources_appended, big_reclose.snapshot_sources_appended
        );
        assert!(small_reclose.snapshot_sources_appended > 0);
        assert_eq!(
            small_reclose.source_entries_compared, 0,
            "structural authority must publish source additions without comparing predecessor entries"
        );
        assert_eq!(
            big_reclose.source_entries_compared, 0,
            "structural authority must publish source additions without comparing predecessor entries"
        );
        // The accepted-read provenance manifest is O(delta) through the same
        // mechanism: acquisition extends the assembler's cached manifest with
        // only the newly accepted entries (never a full rebuild), and the
        // publication takes the shared segment identity as its authority for the
        // parent's provenance, so the fallback comparison path never touches a
        // predecessor read entry.
        assert_eq!(
            small_reclose.manifest_entries_rebuilt, 0,
            "acquisition must never rebuild a full accepted-read manifest"
        );
        assert_eq!(
            big_reclose.manifest_entries_rebuilt, 0,
            "acquisition must never rebuild a full accepted-read manifest"
        );
        assert_eq!(
            small_reclose.manifest_entries_appended, big_reclose.manifest_entries_appended,
            "manifest extension must not depend on the predecessor topology: small={} big={}",
            small_reclose.manifest_entries_appended, big_reclose.manifest_entries_appended
        );
        assert!(small_reclose.manifest_entries_appended > 0);
        assert_eq!(
            small_reclose.read_entries_compared, 0,
            "structural authority must publish provenance additions without comparing predecessor entries"
        );
        assert_eq!(
            big_reclose.read_entries_compared, 0,
            "structural authority must publish provenance additions without comparing predecessor entries"
        );
        // The PARSE projection is O(delta) on the successor path too: each
        // re-close stage extends the retained predecessor parsed program and
        // presentation order (never materializing a whole-program view), keys
        // on the published lineage identity plus the appended segment (never
        // re-hashing predecessor content), dispatches only the appended
        // modules' parse queries, and classifies invalidation over the delta
        // alone.
        assert_eq!(
            small_reclose.parse_sources_materialized, 0,
            "a successor stage must never materialize a whole-program parse projection"
        );
        assert_eq!(
            big_reclose.parse_sources_materialized, 0,
            "a successor stage must never materialize a whole-program parse projection"
        );
        assert_eq!(
            small_reclose.parse_key_entries_compared, big_reclose.parse_key_entries_compared,
            "successor parse keys must not depend on the predecessor topology: small={} big={}",
            small_reclose.parse_key_entries_compared, big_reclose.parse_key_entries_compared
        );
        // This fixture has two exact parse stages: Option+StrBuf, followed by
        // ArrayBuf+RawBuf. Each stage keys only its own two-module segment, for
        // 2+2=4 key entries. A cumulative lineage key would charge 2+4=6 here
        // while dispatching the same four modules.
        assert_eq!(
            small_reclose.parse_key_entries_compared, 4,
            "successor parse key work must be exact per-stage segment, not cumulative lineage"
        );
        assert_eq!(
            small_reclose.parse_modules_dispatched, big_reclose.parse_modules_dispatched,
            "successor parse dispatch must not depend on the predecessor topology: small={} big={}",
            small_reclose.parse_modules_dispatched, big_reclose.parse_modules_dispatched
        );
        assert_eq!(
            small_reclose.parse_modules_dispatched, 4,
            "the two exact stages dispatch the four newly acquired trusted modules once"
        );
        assert_eq!(
            small_reclose.parse_invalidation_entries_compared,
            big_reclose.parse_invalidation_entries_compared,
            "successor parse invalidation must not depend on the predecessor topology: small={} big={}",
            small_reclose.parse_invalidation_entries_compared,
            big_reclose.parse_invalidation_entries_compared
        );
        assert!(small_reclose.parse_invalidation_entries_compared > 0);
        // The successor observes its predecessor parse through the
        // exact-terminal adoption capability — by node incarnation, never by
        // key — proven mechanically by the rue-query frozen-key regression
        // (`adoption_never_hashes_or_compares_the_predecessor_key`).
        // Additive successor adoption keeps the predecessor's immutable source
        // leaf live, so acquisition invalidates NO retained frontend terminal —
        // the predecessor's retained downstream is never walked.
        assert_eq!(
            small_reclose.frontend_invalidations, 0,
            "additive successor adoption must not invalidate retained frontend terminals"
        );
        assert_eq!(
            big_reclose.frontend_invalidations, 0,
            "additive successor adoption must not invalidate retained frontend terminals"
        );
        // The re-close genuinely did work (it discovered and reduced the new
        // leaves' edges); the flat deltas are not a vacuous zero.
        assert!(small_reclose.frontier_roots > 0);
        assert!(small_reclose.records_reduced > 0);
        assert!(small_reclose.overlay_leaves_published > 0);

        // Each of the four trusted leaves is read exactly once, and the project
        // reads are exactly the project's own modules — nothing re-read: the small
        // project has only its root, the big project its root plus a/b/c.
        assert_eq!(trusted_read_count(&small.read_manifest), 4);
        assert_eq!(trusted_read_count(&big.read_manifest), 4);
        assert_eq!(project_read_count(&small.read_manifest), 1);
        assert_eq!(project_read_count(&big.read_manifest), 4);

        // STRUCTURAL LINEAGE: the committed successor retains the predecessor
        // close's root segment `Arc` as a stable witness for all three additive
        // artifacts, even if bounded size-tiered storage compacted. Each exact
        // delta is non-vacuous and independent of predecessor topology.
        let artifacts = ["graph records", "plan groups", "resolution modules"];
        for acq in [&small_acq, &big_acq] {
            let before = acq
                .sharing_before
                .expect("initial close has committed artifacts");
            let after = acq
                .sharing_after
                .expect("successor close has committed artifacts");
            for (index, name) in artifacts.iter().enumerate() {
                let (before_ptr, _) = before[index];
                let (after_ptr, after_delta) = after[index];
                assert_eq!(
                    before_ptr, after_ptr,
                    "the successor must retain the predecessor {name} lineage witness"
                );
                assert!(after_delta > 0, "the successor delta must carry new {name}");
            }
        }
        let small_before = small_acq.sharing_before.unwrap();
        let big_before = big_acq.sharing_before.unwrap();
        let small_after = small_acq.sharing_after.unwrap();
        let big_after = big_acq.sharing_after.unwrap();
        for (index, name) in artifacts.iter().enumerate() {
            // The initial close's own delta IS the project's discovery wave: one
            // publication carries every module the closure reached, so the
            // closing stage of a fresh close extends the first round's flat plan
            // by whatever the wave found (ADR-0075). The small project's root
            // imports nothing and closes on its first round, so its delta is
            // empty; the big project's wave carries `a`, `b`, and `c`. That the
            // predecessor delta tracks project topology this way is what makes
            // the equal successor deltas below a real independence proof rather
            // than a comparison of two zeroes.
            assert_eq!(
                small_before[index].1, 0,
                "a close with nothing to discover has no {name} delta"
            );
            assert_eq!(
                small_after[index].1, big_after[index].1,
                "the successor {name} delta size must be independent of the predecessor topology"
            );
        }
        assert!(
            big_before.iter().any(|(_, delta)| *delta > 0),
            "the big project's initial close carries its own discovery wave's delta"
        );
    }

    /// A manifest that denies a newly introduced transitive helper (`arraybuf.rue`,
    /// pulled in by `strbuf.rue`) surfaces as a typed hermetic denial attributed to
    /// that helper — not as toolchain corruption, and not attributed to the first
    /// parked demand (`option`).
    #[test]
    fn read_line_transitive_manifest_denial_is_hermetic_and_attributed_to_helper() {
        let project = TestDir::new("transitive-denied-project");
        let stdlib = TestDir::new("transitive-denied-std");
        let main = project.write("main.rue", READ_LINE_ROOT);
        let std_root = write_read_line_std(&stdlib);
        // Allow the root and every trusted leaf EXCEPT arraybuf.rue.
        let root_canonical = fs::canonicalize(&main).unwrap();
        let option_canonical = fs::canonicalize(std_root.join("option.rue")).unwrap();
        let strbuf_canonical = fs::canonicalize(std_root.join("strbuf.rue")).unwrap();
        let rawbuf_canonical = fs::canonicalize(std_root.join("rawbuf.rue")).unwrap();
        let manifest = manifest_allowing(
            &project,
            &[
                &root_canonical,
                &option_canonical,
                &strbuf_canonical,
                &rawbuf_canonical,
            ],
        );

        let error = load_and_acquire(&main, Some(manifest), Some(&std_root))
            .expect_err("a manifest-denied transitive helper cannot be acquired");
        let SourceLoadError::HermeticDenial(denial) = &error else {
            panic!("a transitive manifest denial must be a hermetic denial: {error:?}");
        };
        let message = denial.to_string();
        assert!(
            message.contains("arraybuf.rue"),
            "the denial must name the denied helper: {message}"
        );
        assert!(
            !message.contains("option.rue"),
            "the denial must not be attributed to the first demand: {message}"
        );
    }

    /// A malformed transitive helper (`arraybuf.rue` with garbage, imported by
    /// `strbuf.rue`) is classified as a malformed toolchain module attributed to
    /// `arraybuf.rue` — not to `option.rue` or `strbuf.rue`.
    #[test]
    fn read_line_malformed_transitive_helper_is_attributed_to_that_helper() {
        let project = TestDir::new("transitive-malformed-project");
        let stdlib = TestDir::new("transitive-malformed-std");
        let main = project.write("main.rue", READ_LINE_ROOT);
        let std_root = write_read_line_std(&stdlib);
        // Corrupt only the transitive helper; option and strbuf remain valid.
        stdlib.write("arraybuf.rue", MALFORMED_OPTION);

        let error = load_and_acquire(&main, None, Some(&std_root))
            .expect_err("a malformed transitive helper is a toolchain-integrity error");
        let SourceLoadError::Toolchain(ToolchainIntegrityError::Malformed {
            logical_path,
            path,
            ..
        }) = &error
        else {
            panic!("a malformed transitive helper must classify as Malformed: {error:?}");
        };
        assert!(
            logical_path.contains("arraybuf.rue"),
            "the malformed leaf must be named by its logical path: {logical_path}"
        );
        assert!(
            path.to_string_lossy().contains("arraybuf.rue"),
            "the malformed leaf must be named by its filesystem path: {}",
            path.display()
        );
        assert!(
            !logical_path.contains("option.rue") && !logical_path.contains("strbuf.rue"),
            "the malformed leaf must not be attributed to option or strbuf: {logical_path}"
        );
    }

    /// A missing transitive helper (`arraybuf.rue` absent though `strbuf.rue`
    /// imports it) is a toolchain-integrity error identifying that leaf.
    #[test]
    fn read_line_missing_transitive_helper_identifies_that_helper() {
        let project = TestDir::new("transitive-missing-project");
        let stdlib = TestDir::new("transitive-missing-std");
        let main = project.write("main.rue", READ_LINE_ROOT);
        // Write the tree, then remove the transitive helper strbuf imports.
        let std_root = write_read_line_std(&stdlib);
        fs::remove_file(std_root.join("arraybuf.rue")).unwrap();

        let error = load_and_acquire(&main, None, Some(&std_root))
            .expect_err("a missing transitive helper is a toolchain-integrity error");
        let SourceLoadError::Toolchain(ToolchainIntegrityError::Missing { logical_path, path }) =
            &error
        else {
            panic!("a missing transitive helper must classify as Missing: {error:?}");
        };
        assert!(
            logical_path.contains("arraybuf.rue")
                || path.to_string_lossy().contains("arraybuf.rue"),
            "the missing leaf must be named: logical={logical_path} path={}",
            path.display()
        );
        assert!(
            !logical_path.contains("option.rue"),
            "the missing leaf must not be attributed to the first demand: {logical_path}"
        );
    }
}
