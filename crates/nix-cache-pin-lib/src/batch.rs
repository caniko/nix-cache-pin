//! Select, classify, and execute aggregate batch cache-pin runs.

use crate::{
    config::PinConfig,
    error::Error,
    ext::ExternalCommands,
    hydra::{self, HydraTraffic},
    merge::group_configs,
    narinfo::VerifyResult,
    output::ProbeEvidence,
    runner::{self, FindResult},
    transaction,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;

/// A requested pin name that was not present in the supplied configurations.
#[derive(Debug, thiserror::Error)]
#[error("unknown pin '{name}' (configured: {})", configured.join(", "))]
pub struct UnknownPin {
    pub name: String,
    pub configured: Vec<String>,
}

/// Keep the requested pin and all pins sharing its input, in original order.
/// Without a pin name, keep all configurations.
pub fn select_configs(
    mut configs: Vec<PinConfig>,
    pin: Option<&str>,
) -> Result<Vec<PinConfig>, UnknownPin> {
    if let Some(name) = pin {
        let Some(input) = configs
            .iter()
            .find(|cfg| cfg.name == name)
            .map(|cfg| cfg.input_name.clone())
        else {
            return Err(UnknownPin {
                name: name.into(),
                configured: configs.into_iter().map(|cfg| cfg.name).collect(),
            });
        };
        configs.retain(|cfg| cfg.input_name == input);
    }
    Ok(configs)
}

#[derive(Debug)]
pub struct SearchFailure {
    pub pin: String,
    pub reason: SearchFailureReason,
}

#[derive(Debug, thiserror::Error)]
pub enum SearchFailureReason {
    #[error("no revision found with all packages cached")]
    NoRevision,
    #[error(transparent)]
    Search(Error),
}

/// Return `(config, revision)` apply candidates only if every search succeeded,
/// or all failures otherwise. Preserve input order in either case.
///
/// Inspect logs and probes on the original results before calling this
/// function. It consumes those results but does not apply any changes.
pub fn classify_search_results(
    results: Vec<FindResult>,
) -> Result<Vec<(PinConfig, String)>, Vec<SearchFailure>> {
    let mut candidates = Vec::with_capacity(results.len());
    let mut failures = Vec::new();
    for FindResult {
        config, target_rev, ..
    } in results
    {
        let reason = match target_rev {
            Ok(Some(rev)) => {
                candidates.push((config, rev));
                continue;
            }
            Ok(None) => SearchFailureReason::NoRevision,
            Err(error) => SearchFailureReason::Search(error),
        };
        failures.push(SearchFailure {
            pin: config.name,
            reason,
        });
    }
    if failures.is_empty() {
        Ok(candidates)
    } else {
        Err(failures)
    }
}

/// Compute a lowercase hexadecimal SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Options for an in-process aggregate cache-pin run across one or all pins.
#[derive(Debug, Clone)]
pub struct AggregateRunOptions {
    /// Optional pin name selecting that pin and all peers sharing its input.
    pub pin: Option<String>,
    /// Evaluate and search without mutating flake files or lockfiles.
    pub dry_run: bool,
    /// Stop each pin search on the first cache miss.
    pub fail_fast: bool,
    /// Skip `nix flake lock` updates during apply.
    pub no_lock: bool,
    /// Show live TTY spinners instead of buffered output.
    pub use_spinner: bool,
    /// Emit transactional update progress headers and write derived manifest.
    pub update_manifest: bool,
    /// Path to `flake.lock` hashed before and after apply for run evidence.
    pub lock_path: PathBuf,
    /// Optional path to the invoking executable recorded in the evidence report.
    pub executable: Option<PathBuf>,
    /// Optional SHA-256 hex digest of `executable` recorded in the report.
    pub executable_sha256: Option<String>,
}

impl AggregateRunOptions {
    /// Default options targeting `flake.lock` in the current directory.
    #[must_use]
    pub fn new(lock_path: impl Into<PathBuf>) -> Self {
        Self {
            pin: None,
            dry_run: false,
            fail_fast: false,
            no_lock: false,
            use_spinner: false,
            update_manifest: false,
            lock_path: lock_path.into(),
            executable: None,
            executable_sha256: None,
        }
    }
}

/// Embedded library identity stamped into [`AggregateReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryIdentity {
    pub version: &'static str,
    pub source_revision: &'static str,
    pub source_sha256: &'static str,
}

impl Default for LibraryIdentity {
    fn default() -> Self {
        Self {
            version: crate::VERSION,
            source_revision: crate::SOURCE_REVISION,
            source_sha256: crate::SOURCE_SHA256,
        }
    }
}

/// Evidence captured for one grouped pin search inside an aggregate run.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRecord {
    pub config: PinConfig,
    pub target_revision: Option<String>,
    pub error: Option<String>,
    pub log: Vec<String>,
    pub probes: Vec<ProbeEvidence>,
}

/// Schema-v1 machine-readable evidence report for an aggregate cache-pin run.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AggregateReport {
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable_sha256: Option<String>,
    pub library: LibraryIdentity,
    pub candidate_lock_sha256: String,
    pub searches: Vec<SearchRecord>,
    pub hydra_traffic: HydraTraffic,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_graph: Option<Vec<VerifyResult>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_lock_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_candidate_lock: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apply_error: Option<String>,
}

/// Lifecycle callbacks allowing callers to record telemetry, UI notices, and
/// durable evidence reports around an aggregate cache-pin run.
pub trait AggregateHooks {
    /// Called after pin selection completes.
    fn on_selected(&mut self, _pin: Option<&str>, _selected: &[PinConfig]) {}

    /// Called after pins are merged into per-input search groups.
    fn on_grouped(&mut self, _group_count: usize) {}

    /// Called after all searches finish and before any apply mutation starts.
    /// Returning `Err` aborts before apply.
    fn on_search_complete(
        &mut self,
        _succeeded: bool,
        _report: &AggregateReport,
    ) -> Result<(), String> {
        Ok(())
    }

    /// Called immediately before transactional apply starts.
    fn on_apply_start(&mut self) {}

    /// Called after transactional apply finishes (whether `Ok` or `Err`).
    fn on_apply_complete(
        &mut self,
        _dry_run: bool,
        _lock_changed: Option<bool>,
        _result: &Result<(), &Error>,
        _report: &AggregateReport,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Default no-op [`AggregateHooks`] implementation.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopAggregateHooks;

impl AggregateHooks for NoopAggregateHooks {}

/// Result of a completed aggregate cache-pin run.
#[derive(Debug)]
pub struct AggregateRunOutcome {
    /// Number of merged per-input pin groups executed (0 when no pins configured).
    pub selected_groups: usize,
    /// Candidate `(config, revision)` pairs selected by search and handed to apply.
    pub applied: Vec<(PinConfig, String)>,
    /// Whether `flake.lock` changed during apply (`None` when skipped or unreadable).
    pub lock_changed: Option<bool>,
    /// Structured evidence report, present whenever at least one group ran.
    pub report: Option<AggregateReport>,
}

/// Error returned by [`run_aggregate`].
#[derive(Debug, thiserror::Error)]
pub enum AggregateRunError {
    #[error(transparent)]
    UnknownPin(#[from] UnknownPin),
    #[error(transparent)]
    Config(Error),
    #[error("failed to read lockfile {}: {source}", path.display())]
    LockRead {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cache-pin search failed; no updates applied")]
    SearchFailed {
        failures: Vec<SearchFailure>,
        report: Box<AggregateReport>,
    },
    #[error("{source}")]
    ApplyFailed {
        #[source]
        source: Error,
        report: Box<AggregateReport>,
    },
    #[error("{0}")]
    Hook(String),
}

/// Execute a complete in-process aggregate cache-pin run:
/// select -> group -> parallel search -> classify -> report -> transactional apply.
pub async fn run_aggregate<E: ExternalCommands + 'static>(
    configs: Vec<PinConfig>,
    options: &AggregateRunOptions,
    ext: &Arc<E>,
    hooks: &mut dyn AggregateHooks,
) -> Result<AggregateRunOutcome, AggregateRunError> {
    let mut selected = select_configs(configs, options.pin.as_deref())?;
    if options.fail_fast {
        for cfg in &mut selected {
            cfg.fail_fast = true;
        }
    }
    hooks.on_selected(options.pin.as_deref(), &selected);
    if selected.is_empty() {
        return Ok(AggregateRunOutcome {
            selected_groups: 0,
            applied: Vec::new(),
            lock_changed: None,
            report: None,
        });
    }

    let groups = group_configs(selected).map_err(AggregateRunError::Config)?;
    hooks.on_grouped(groups.len());

    let merged: Vec<PinConfig> = groups.iter().map(|group| group.merged.clone()).collect();
    let find_results = runner::find_all(merged, options.use_spinner, ext).await;
    let searches: Vec<SearchRecord> = find_results
        .iter()
        .map(|result| SearchRecord {
            config: result.config.clone(),
            target_revision: result.target_rev.as_ref().ok().and_then(|rev| rev.clone()),
            error: result.target_rev.as_ref().err().map(ToString::to_string),
            log: result.output.lines().to_vec(),
            probes: result.output.probes().to_vec(),
        })
        .collect();

    let candidates = classify_search_results(find_results);
    let lock_bytes =
        std::fs::read(&options.lock_path).map_err(|source| AggregateRunError::LockRead {
            path: options.lock_path.clone(),
            source,
        })?;
    let mut report = AggregateReport {
        schema_version: 1,
        executable: options.executable.clone(),
        executable_sha256: options.executable_sha256.clone(),
        library: LibraryIdentity::default(),
        candidate_lock_sha256: sha256_hex(&lock_bytes),
        searches,
        hydra_traffic: hydra::traffic(),
        final_graph: None,
        final_lock_sha256: None,
        final_candidate_lock: None,
        apply_error: None,
    };
    hooks
        .on_search_complete(candidates.is_ok(), &report)
        .map_err(AggregateRunError::Hook)?;

    let successes = match candidates {
        Ok(successes) => successes,
        Err(failures) => {
            return Err(AggregateRunError::SearchFailed {
                failures,
                report: Box::new(report),
            });
        }
    };
    if successes.is_empty() {
        return Ok(AggregateRunOutcome {
            selected_groups: groups.len(),
            applied: Vec::new(),
            lock_changed: Some(false),
            report: Some(report),
        });
    }

    let lock_before_apply = std::fs::read(&options.lock_path)
        .ok()
        .map(|bytes| sha256_hex(&bytes));
    hooks.on_apply_start();
    let applied = transaction::apply_with_evidence(
        &groups,
        &successes,
        options.dry_run,
        options.no_lock,
        options.update_manifest,
        ext,
    )
    .await;
    let lock_after_apply = std::fs::read(&options.lock_path).map(|bytes| sha256_hex(&bytes));
    let lock_changed = lock_before_apply
        .as_ref()
        .zip(lock_after_apply.as_ref().ok())
        .map(|(before, after)| before != after);

    match applied {
        Ok(evidence) => {
            let final_lock_sha256 =
                lock_after_apply.map_err(|source| AggregateRunError::LockRead {
                    path: options.lock_path.clone(),
                    source,
                })?;
            report.final_graph = Some(evidence);
            report.final_lock_sha256 = Some(final_lock_sha256);
            hooks
                .on_apply_complete(options.dry_run, lock_changed, &Ok(()), &report)
                .map_err(AggregateRunError::Hook)?;
            Ok(AggregateRunOutcome {
                selected_groups: groups.len(),
                applied: successes,
                lock_changed,
                report: Some(report),
            })
        }
        Err(error) => {
            if let Error::FinalGraph {
                evidence,
                candidate_lock,
            } = &error
            {
                report.final_graph = Some(evidence.clone());
                report.final_lock_sha256 = Some(sha256_hex(candidate_lock.as_bytes()));
                report.final_candidate_lock = Some(candidate_lock.clone());
            }
            report.apply_error = Some(error.to_string());
            hooks
                .on_apply_complete(options.dry_run, lock_changed, &Err(&error), &report)
                .map_err(AggregateRunError::Hook)?;
            Err(AggregateRunError::ApplyFailed {
                source: error,
                report: Box::new(report),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::Output;

    fn pin(name: &str, input: &str) -> PinConfig {
        crate::config::test_pin(name, input)
    }

    #[test]
    fn selects_every_pin_for_the_named_pins_input_in_original_order() {
        let pins = vec![
            pin("desktop", "unstable"),
            pin("gpu", "rocm"),
            pin("server", "unstable"),
        ];
        assert_eq!(select_configs(pins.clone(), None).unwrap().len(), 3);
        let error = select_configs(pins.clone(), Some("missing")).unwrap_err();
        assert!(error.to_string().contains("unknown pin 'missing'"));
        assert!(error.to_string().contains("desktop, gpu, server"));
        let selected = select_configs(pins, Some("server")).unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|pin| pin.name.as_str())
                .collect::<Vec<_>>(),
            ["desktop", "server"]
        );
    }

    #[test]
    fn classifies_searches_without_returning_partial_candidates() {
        let search = |name: &str, target_rev| FindResult {
            config: pin(name, name),
            output: Output::buffered(name),
            target_rev,
        };
        assert!(classify_search_results(vec![]).unwrap().is_empty());
        let ready = classify_search_results(vec![
            search("first", Ok(Some("abc".into()))),
            search("second", Ok(Some("def".into()))),
        ])
        .unwrap();
        assert_eq!(ready[0].0.name, "first");
        assert_eq!(ready[0].1, "abc");
        assert_eq!(ready[1].0.name, "second");
        assert_eq!(ready[1].1, "def");

        let failures = classify_search_results(vec![
            search("first", Ok(Some("abc".into()))),
            search("miss", Ok(None)),
            search("error", Err(Error::FailFast { rev: "bad".into() })),
        ])
        .unwrap_err();
        assert_eq!(failures.len(), 2);
        assert_eq!(failures[0].pin, "miss");
        assert!(matches!(
            failures[0].reason,
            SearchFailureReason::NoRevision
        ));
        assert_eq!(failures[1].pin, "error");
        assert!(matches!(
            &failures[1].reason,
            SearchFailureReason::Search(Error::FailFast { rev }) if rev == "bad"
        ));
    }

    #[test]
    fn parses_list_meta_across_schemas_and_rejects_future_versions() {
        use crate::config::{CachePinListMeta, CachePinMetaError};

        let meta = CachePinListMeta::from_json(
            r#"{
                "schemaVersion": 4,
                "pins": {
                    "rocm": {
                        "inputName": "nixpkgs-rocm",
                        "packages": ["blender"],
                        "wishPackages": ["hip"],
                        "consumerFlakeRef": ".",
                        "consumerTargets": {"a": "t.a"},
                        "requiredConsumerTargets": {"b": "t.b"},
                        "lockOnly": true
                    }
                }
            }"#,
        )
        .unwrap();
        assert_eq!(meta.schema_version, 4);
        let rocm = &meta.pins["rocm"];
        assert_eq!(rocm.input_name, "nixpkgs-rocm");
        assert_eq!(rocm.packages, ["blender"]);
        assert_eq!(rocm.wish_packages, ["hip"]);
        assert_eq!(rocm.total_consumer_targets(), 2);
        assert!(rocm.lock_only);

        let err = CachePinListMeta::from_json(r#"{"schemaVersion":5,"pins":{}}"#).unwrap_err();
        assert!(matches!(err, CachePinMetaError::UnsupportedSchema(5)));
    }

    #[test]
    fn current_system_returns_valid_nix_triple() {
        let system = crate::config::current_system().unwrap();
        assert!(system.contains('-'), "unexpected system: {system}");
    }

    #[tokio::test]
    async fn run_aggregate_handles_empty_configs_and_unknown_pin() {
        let ext = Arc::new(crate::ext::RealCommands);
        let opts = AggregateRunOptions::new("flake.lock");
        let outcome = run_aggregate(Vec::new(), &opts, &ext, &mut NoopAggregateHooks)
            .await
            .unwrap();
        assert_eq!(outcome.selected_groups, 0);
        assert!(outcome.applied.is_empty());
        assert!(outcome.report.is_none());

        let mut missing_opts = AggregateRunOptions::new("flake.lock");
        missing_opts.pin = Some("missing".into());
        let err = run_aggregate(
            vec![pin("desktop", "unstable")],
            &missing_opts,
            &ext,
            &mut NoopAggregateHooks,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AggregateRunError::UnknownPin(_)));
    }

    #[test]
    fn aggregate_report_serializes_expected_schema_v1_keys() {
        let report = AggregateReport {
            schema_version: 1,
            executable: Some(PathBuf::from("/bin/example")),
            executable_sha256: Some("abc".into()),
            library: LibraryIdentity::default(),
            candidate_lock_sha256: "def".into(),
            searches: Vec::new(),
            hydra_traffic: HydraTraffic::default(),
            final_graph: None,
            final_lock_sha256: None,
            final_candidate_lock: None,
            apply_error: None,
        };
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["schemaVersion"], 1);
        assert_eq!(json["executable"], "/bin/example");
        assert_eq!(json["executableSha256"], "abc");
        assert_eq!(json["candidateLockSha256"], "def");
        assert!(json.get("hydraTraffic").is_some());
        assert!(json.get("finalGraph").is_none());
    }
}
