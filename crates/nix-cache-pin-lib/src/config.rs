use crate::hydra::{HydraPolicy, DEFAULT_HYDRA_MAX_CONCURRENCY, DEFAULT_HYDRA_MIN_INTERVAL_MS};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// Validated `cachePinMeta` output with pins sorted by name.
#[derive(Debug)]
pub struct CachePinMeta {
    pub schema_version: u64,
    pub pins: Vec<PinConfig>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CachePinMetaError {
    #[error("failed to parse cachePinMeta JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("cachePinMeta requires an integer schemaVersion")]
    InvalidSchema,
    #[error("cachePinMeta schemaVersion {0} is not supported (expected 1..=4)")]
    UnsupportedSchema(u64),
    #[error("cachePinMeta requires a pins object")]
    InvalidPins,
    #[error("invalid cache-pin '{name}': {source}")]
    InvalidPin {
        name: String,
        #[source]
        source: crate::error::Error,
    },
}

impl CachePinMeta {
    /// Decode the JSON value of a flake's `cachePinMeta` output (schemas 1–4).
    ///
    /// Only JSON `null` returns `Ok(None)`, for callers evaluating
    /// `cachePinMeta or null`. An empty pin map is present metadata. Invalid
    /// metadata is always an error. The pin map key supplies each name, and
    /// `system` supplies the architecture only when `arch` is missing or null.
    pub fn from_json(raw: &str, system: &str) -> Result<Option<Self>, CachePinMetaError> {
        let mut value: Value = serde_json::from_str(raw)?;
        if value.is_null() {
            return Ok(None);
        }
        let schema_version = value["schemaVersion"]
            .as_u64()
            .ok_or(CachePinMetaError::InvalidSchema)?;
        if !(1..=4).contains(&schema_version) {
            return Err(CachePinMetaError::UnsupportedSchema(schema_version));
        }
        let Some(Value::Object(specs)) = value.get_mut("pins").map(Value::take) else {
            return Err(CachePinMetaError::InvalidPins);
        };
        let mut pins = Vec::with_capacity(specs.len());
        for (name, spec) in specs {
            let invalid = |source| CachePinMetaError::InvalidPin {
                name: name.clone(),
                source,
            };
            let Value::Object(mut spec) = spec else {
                return Err(invalid(crate::error::Error::Config(
                    "pin must be a JSON object".into(),
                )));
            };
            spec.insert("name".into(), name.clone().into());
            if spec.get("arch").is_none_or(Value::is_null) {
                spec.insert("arch".into(), system.into());
            }
            let config: PinConfig = serde_json::from_value(Value::Object(spec))
                .map_err(|error| invalid(error.into()))?;
            config.validate().map_err(invalid)?;
            pins.push(config);
        }
        pins.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Some(Self {
            schema_version,
            pins,
        }))
    }
}

/// Canonical pure-eval Nix arguments for evaluating a flake's `.#cachePinMeta`.
pub const CACHE_PIN_META_EVAL_ARGS: &[&str] = &[
    "eval",
    "--option",
    "pure-eval",
    "true",
    "--no-write-lock-file",
    "--no-update-lock-file",
    "--no-allow-import-from-derivation",
    "--json",
    ".#cachePinMeta",
];

/// Map the current Rust compilation target to a Nix system string without
/// spawning a Nix subprocess.
pub fn current_system() -> Result<String, crate::error::Error> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        other => {
            return Err(crate::error::Error::Config(format!(
                "unsupported architecture for cache-pin: {other}"
            )));
        }
    };
    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "darwin",
        other => {
            return Err(crate::error::Error::Config(format!(
                "unsupported OS for cache-pin: {other}"
            )));
        }
    };
    Ok(format!("{arch}-{os}"))
}

/// Lenient `cachePinMeta` view for listing pins without requiring complete
/// search/Hydra fields.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct CachePinListMeta {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub pins: BTreeMap<String, PinSummary>,
}

/// Summary of one pin entry from `cachePinMeta` for inspection and listing.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct PinSummary {
    #[serde(rename = "inputName")]
    pub input_name: String,
    pub packages: Vec<String>,
    #[serde(default, rename = "wishPackages")]
    pub wish_packages: Vec<String>,
    #[serde(default, rename = "consumerFlakeRef")]
    pub consumer_flake_ref: Option<String>,
    #[serde(default, rename = "consumerTargets")]
    pub consumer_targets: BTreeMap<String, String>,
    #[serde(default, rename = "requiredConsumerTargets")]
    pub required_consumer_targets: BTreeMap<String, String>,
    #[serde(default, rename = "lockOnly")]
    pub lock_only: bool,
}

impl PinSummary {
    /// Total number of optional and required consumer targets declared for this pin.
    #[must_use]
    pub fn total_consumer_targets(&self) -> usize {
        self.consumer_targets.len() + self.required_consumer_targets.len()
    }
}

impl CachePinListMeta {
    /// Parse `cachePinMeta` JSON for listing/inspection (schemas 1–4).
    pub fn from_json(raw: &str) -> Result<Self, CachePinMetaError> {
        let meta: Self = serde_json::from_str(raw)?;
        if !(1..=4).contains(&meta.schema_version) {
            return Err(CachePinMetaError::UnsupportedSchema(u64::from(
                meta.schema_version,
            )));
        }
        Ok(meta)
    }
}

fn default_hydra_max_concurrency() -> u16 {
    DEFAULT_HYDRA_MAX_CONCURRENCY
}

fn default_hydra_min_interval_ms() -> u32 {
    DEFAULT_HYDRA_MIN_INTERVAL_MS
}

fn is_default_hydra_max_concurrency(value: &u16) -> bool {
    *value == DEFAULT_HYDRA_MAX_CONCURRENCY
}

fn is_default_hydra_min_interval_ms(value: &u32) -> bool {
    *value == DEFAULT_HYDRA_MIN_INTERVAL_MS
}

#[derive(Debug, Clone, Deserialize, serde::Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VersionConstraint {
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub taints: Vec<String>,
    #[serde(default = "default_version_attr")]
    pub version_attr: String,
}

fn default_version_attr() -> String {
    "version".to_string()
}

/// Shut down after a server compromise (xddxdd/nix-cachyos-kernel#110). Its
/// maintainer will return under a new URL and key, so this host must never be
/// consulted again, not even as an availability oracle.
const COMPROMISED_CACHE_HOST: &str = "attic.xuyh0120.win";

/// Compare the host the lookup will actually reach: URL parsing lowercases and
/// percent-decodes the authority (`attic%2exuyh0120.win`), so a raw substring
/// match alone can be bypassed.
pub(crate) fn is_compromised_cache(cache: &str) -> bool {
    let host = reqwest::Url::parse(cache)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default();
    let host = host.trim_end_matches('.');
    host == COMPROMISED_CACHE_HOST
        || host.ends_with(&format!(".{COMPROMISED_CACHE_HOST}"))
        || cache.to_ascii_lowercase().contains(COMPROMISED_CACHE_HOST)
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PinConfig {
    pub name: String,
    pub packages: Vec<String>,
    #[serde(default)]
    pub wish_packages: Vec<String>,
    /// Optional paths in the consuming flake. When present, package names
    /// listed in `packages`/`wishPackages` select these paths instead of
    /// evaluating the source flake directly. This preserves follows,
    /// overlays, and consumer-specific package overrides.
    #[serde(default)]
    pub consumer_flake_ref: Option<String>,
    #[serde(default)]
    pub consumer_targets: BTreeMap<String, String>,
    /// Internal final-graph targets select locked input metadata, not outputs.
    #[serde(default, skip_deserializing)]
    pub locked_input_targets: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub required_consumer_targets: BTreeMap<String, String>,
    pub input_name: String,
    pub attr_prefix: String,
    pub python_packages: Option<String>,
    #[serde(serialize_with = "crate::narinfo::serialize_cache_urls")]
    pub caches: Vec<String>,
    pub hydra_jobset: String,
    pub hydra_url: String,
    pub hydra_job_pattern: String,
    pub hydra_rev_input: String,
    #[serde(
        default = "default_hydra_max_concurrency",
        skip_serializing_if = "is_default_hydra_max_concurrency"
    )]
    pub hydra_max_concurrency: u16,
    #[serde(
        default = "default_hydra_min_interval_ms",
        skip_serializing_if = "is_default_hydra_min_interval_ms"
    )]
    pub hydra_min_interval_ms: u32,
    pub depth: usize,
    pub branch: String,
    #[serde(default)]
    pub branch_fallbacks: Vec<String>,
    pub flake_ref: String,
    pub flake_output: String,
    pub fail_fast: bool,
    pub arch: String,
    #[serde(default)]
    pub lock_only: bool,
    #[serde(default)]
    pub verify_closure: bool,
    #[serde(default)]
    pub version_constraints: HashMap<String, VersionConstraint>,
    /// Optional override from JSON; computed from attr_prefix + python_packages if absent.
    full_attr_prefix: Option<String>,
}

impl PinConfig {
    pub fn required_labels(&self) -> Vec<String> {
        self.packages
            .iter()
            .cloned()
            .chain(self.required_consumer_targets.keys().cloned())
            .collect()
    }

    pub fn full_attr_prefix(&self) -> &str {
        if let Some(ref fap) = self.full_attr_prefix {
            return fap;
        }
        if let Some(ref pp) = self.python_packages {
            pp
        } else {
            &self.attr_prefix
        }
    }

    pub fn from_json(json: &str) -> crate::error::Result<Self> {
        let cfg: Self = serde_json::from_str(json)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn from_file(path: &std::path::Path) -> crate::error::Result<Self> {
        let content = std::fs::read_to_string(path)?;
        Self::from_json(&content)
    }

    fn validate(&self) -> crate::error::Result<()> {
        HydraPolicy::from_config(self)?;
        if self.caches.iter().any(|cache| is_compromised_cache(cache)) {
            return Err(crate::error::Error::Config(format!(
                "caches must not include {COMPROMISED_CACHE_HOST}: that cache was compromised (https://github.com/xddxdd/nix-cachyos-kernel/issues/110)"
            )));
        }
        if self.name == "update" {
            return Err(crate::error::Error::Config(
                "'update' is a reserved pin name".to_string(),
            ));
        }
        if let Some(package) = self
            .packages
            .iter()
            .find(|package| self.wish_packages.contains(package))
        {
            return Err(crate::error::Error::Config(format!(
                "packages and wishPackages overlap: {package}"
            )));
        }
        if !self.consumer_targets.is_empty() && self.consumer_flake_ref.is_none() {
            return Err(crate::error::Error::Config(
                "consumerTargets requires consumerFlakeRef".to_string(),
            ));
        }
        if !self.required_consumer_targets.is_empty() && self.consumer_flake_ref.is_none() {
            return Err(crate::error::Error::Config(
                "requiredConsumerTargets requires consumerFlakeRef".to_string(),
            ));
        }
        if let Some(label) = self.required_consumer_targets.keys().find(|label| {
            self.packages.contains(label)
                || self.wish_packages.contains(label)
                || self.consumer_targets.contains_key(*label)
        }) {
            return Err(crate::error::Error::Config(format!(
                "requiredConsumerTargets label '{label}' overlaps packages, wishPackages, or consumerTargets"
            )));
        }
        if !self.consumer_targets.is_empty() {
            let tracked: std::collections::BTreeSet<&str> = self
                .packages
                .iter()
                .chain(&self.wish_packages)
                .map(String::as_str)
                .collect();
            let missing: Vec<&str> = tracked
                .iter()
                .filter(|package| !self.consumer_targets.contains_key(**package))
                .copied()
                .collect();
            let extra: Vec<&str> = self
                .consumer_targets
                .keys()
                .map(String::as_str)
                .filter(|package| !tracked.contains(package))
                .collect();
            if !missing.is_empty() || !extra.is_empty() {
                return Err(crate::error::Error::Config(format!(
                    "consumerTargets must cover tracked packages: missing [{}], untracked [{}]",
                    missing.join(", "),
                    extra.join(", ")
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
fn test_pin_spec(input: &str) -> serde_json::Value {
    serde_json::json!({
        "inputName": input, "packages": ["hello"], "attrPrefix": "pkgs", "caches": [],
        "hydraJobset": "jobset", "hydraUrl": "hydra", "hydraJobPattern": "pattern",
        "hydraRevInput": "nixpkgs", "depth": 1, "branch": "main",
        "flakeRef": "github:NixOS/nixpkgs", "flakeOutput": "legacyPackages", "failFast": false
    })
}

#[cfg(test)]
pub(crate) fn test_pin(name: &str, input: &str) -> PinConfig {
    let mut spec = test_pin_spec(input);
    spec["name"] = name.into();
    spec["arch"] = "x86_64-linux".into();
    PinConfig::from_json(&spec.to_string()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_all_metadata_schema_versions() {
        use serde_json::json;

        let mut pin = test_pin_spec("unstable");
        for version in 1..=4 {
            match version {
                2 => pin["versionConstraints"] = json!({"hello": {"target": "< 3"}}),
                3 => {
                    pin["consumerFlakeRef"] = json!(".");
                    pin["consumerTargets"] = json!({"hello": "packages.hello"});
                    pin["lockOnly"] = json!(true);
                }
                4 => pin["requiredConsumerTargets"] = json!({"extra": "packages.extra"}),
                _ => {}
            }
            let raw = json!({"schemaVersion": version, "pins": {"main": pin}});
            let meta = CachePinMeta::from_json(&raw.to_string(), "x86_64-linux")
                .unwrap()
                .unwrap();
            assert_eq!(meta.schema_version, version);
            let config = &meta.pins[0];
            assert_eq!(config.name, "main");
            assert_eq!(config.arch, "x86_64-linux");
            assert_eq!(
                config.version_constraints.contains_key("hello"),
                version >= 2
            );
            assert_eq!(config.consumer_targets.contains_key("hello"), version >= 3);
            assert_eq!(config.lock_only, version >= 3);
            assert_eq!(
                config.required_consumer_targets.contains_key("extra"),
                version >= 4
            );
        }
    }

    #[test]
    fn resolves_null_and_missing_arch_without_replacing_an_explicit_arch() {
        use serde_json::json;

        let missing = test_pin_spec("one");
        let mut null_arch = test_pin_spec("two");
        null_arch["arch"] = serde_json::Value::Null;
        let mut explicit = test_pin_spec("three");
        explicit["name"] = json!("ignored");
        explicit["arch"] = json!("aarch64-linux");
        let raw =
            json!({"schemaVersion": 4, "pins": {"c": explicit, "b": null_arch, "a": missing}});
        let meta = CachePinMeta::from_json(&raw.to_string(), "aarch64-darwin")
            .unwrap()
            .unwrap();
        assert_eq!(
            meta.pins
                .iter()
                .map(|pin| (pin.name.as_str(), pin.arch.as_str()))
                .collect::<Vec<_>>(),
            [
                ("a", "aarch64-darwin"),
                ("b", "aarch64-darwin"),
                ("c", "aarch64-linux")
            ]
        );
    }

    #[test]
    fn distinguishes_absent_empty_and_invalid_metadata() {
        assert!(CachePinMeta::from_json(" \n null ", "x86_64-linux")
            .unwrap()
            .is_none());
        let empty = CachePinMeta::from_json(r#"{"schemaVersion":1,"pins":{}}"#, "x86_64-linux")
            .unwrap()
            .unwrap();
        assert!(empty.pins.is_empty());
        for invalid in [
            "",
            "{",
            "false",
            "[]",
            r#""null""#,
            "{}",
            r#"{"schemaVersion":"4","pins":{}}"#,
            r#"{"schemaVersion":4}"#,
            r#"{"schemaVersion":4,"pins":null}"#,
            r#"{"schemaVersion":4,"pins":{"main":null}}"#,
        ] {
            assert!(
                CachePinMeta::from_json(invalid, "x86_64-linux").is_err(),
                "{invalid}"
            );
        }
        for version in [0, 5] {
            let raw = serde_json::json!({"schemaVersion": version, "pins": {}});
            assert!(matches!(
                CachePinMeta::from_json(&raw.to_string(), "x86_64-linux"),
                Err(CachePinMetaError::UnsupportedSchema(found)) if found == version
            ));
        }
    }

    #[test]
    fn rejects_invalid_pin_fields_and_preserves_validation_errors() {
        let mut pin = test_pin_spec("unstable");
        pin["arch"] = 42.into();
        let raw = |pin| serde_json::json!({"schemaVersion":4,"pins":{"main":pin}}).to_string();
        let err = CachePinMeta::from_json(&raw(pin.clone()), "x86_64-linux").unwrap_err();
        assert!(matches!(err, CachePinMetaError::InvalidPin { name, .. } if name == "main"));

        pin["arch"] = serde_json::Value::Null;
        pin["requiredConsumerTargets"] = serde_json::json!({"extra":"packages.extra"});
        let err = CachePinMeta::from_json(&raw(pin), "x86_64-linux").unwrap_err();
        assert!(err.to_string().contains("requires consumerFlakeRef"));
    }

    #[test]
    fn test_full_attr_prefix_with_python() {
        let cfg = PinConfig {
            name: "test".into(),
            packages: vec![],
            wish_packages: vec![],
            consumer_flake_ref: None,
            consumer_targets: BTreeMap::new(),
            locked_input_targets: Default::default(),
            required_consumer_targets: BTreeMap::new(),
            input_name: "nixpkgs".into(),
            attr_prefix: "pkgsRocm".into(),
            python_packages: Some("python313Packages".into()),
            caches: vec![],
            hydra_jobset: "nixpkgs/trunk".into(),
            hydra_url: "https://hydra.nixos.org".into(),
            hydra_job_pattern: "{jobset}/{pkg}.{arch}".into(),
            hydra_rev_input: "nixpkgs".into(),
            hydra_max_concurrency: DEFAULT_HYDRA_MAX_CONCURRENCY,
            hydra_min_interval_ms: DEFAULT_HYDRA_MIN_INTERVAL_MS,
            depth: 15,
            branch: "nixpkgs-unstable".into(),
            branch_fallbacks: vec![],
            flake_ref: "github:NixOS/nixpkgs".into(),
            flake_output: "legacyPackages".into(),
            fail_fast: false,
            arch: "x86_64-linux".into(),
            lock_only: false,
            verify_closure: false,
            version_constraints: HashMap::new(),
            full_attr_prefix: None,
        };
        assert_eq!(cfg.full_attr_prefix(), "python313Packages");
    }

    #[test]
    fn test_full_attr_prefix_without_python() {
        let cfg = PinConfig {
            name: "test".into(),
            packages: vec![],
            wish_packages: vec![],
            consumer_flake_ref: None,
            consumer_targets: BTreeMap::new(),
            locked_input_targets: Default::default(),
            required_consumer_targets: BTreeMap::new(),
            input_name: "nixpkgs".into(),
            attr_prefix: "pkgsRocm".into(),
            python_packages: None,
            caches: vec![],
            hydra_jobset: "nixpkgs/trunk".into(),
            hydra_url: "https://hydra.nixos.org".into(),
            hydra_job_pattern: "{jobset}/{pkg}.{arch}".into(),
            hydra_rev_input: "nixpkgs".into(),
            hydra_max_concurrency: DEFAULT_HYDRA_MAX_CONCURRENCY,
            hydra_min_interval_ms: DEFAULT_HYDRA_MIN_INTERVAL_MS,
            depth: 15,
            branch: "nixpkgs-unstable".into(),
            branch_fallbacks: vec![],
            flake_ref: "github:NixOS/nixpkgs".into(),
            flake_output: "legacyPackages".into(),
            fail_fast: false,
            arch: "x86_64-linux".into(),
            lock_only: false,
            verify_closure: false,
            version_constraints: HashMap::new(),
            full_attr_prefix: None,
        };
        assert_eq!(cfg.full_attr_prefix(), "pkgsRocm");
    }

    #[test]
    fn test_full_attr_prefix_json_override() {
        let json = r#"{
            "name": "test",
            "packages": [],
            "inputName": "nixpkgs",
            "attrPrefix": "pkgsRocm",
            "pythonPackages": "python313Packages",
            "caches": [],
            "hydraJobset": "nixpkgs/trunk",
            "hydraUrl": "https://hydra.nixos.org",
            "hydraJobPattern": "{jobset}/{pkg}.{arch}",
            "hydraRevInput": "nixpkgs",
            "depth": 15,
            "branch": "nixpkgs-unstable",
            "flakeRef": "github:NixOS/nixpkgs",
            "flakeOutput": "legacyPackages",
            "failFast": false,
            "arch": "x86_64-linux",
            "fullAttrPrefix": "overridden"
        }"#;
        let cfg = PinConfig::from_json(json).unwrap();
        assert_eq!(cfg.full_attr_prefix(), "overridden");
    }

    #[test]
    fn test_deserialize_minimal() {
        let json = r#"{
            "name": "rocm",
            "packages": ["torchWithRocm", "torchvision"],
            "inputName": "nixpkgs-rocm",
            "attrPrefix": "pkgsRocm",
            "pythonPackages": "python313Packages",
            "caches": ["https://cache.nixos.org"],
            "hydraJobset": "nixpkgs/trunk",
            "hydraUrl": "https://hydra.nixos.org",
            "hydraJobPattern": "{jobset}/{fullAttrPrefix}.{pkg}.{arch}",
            "hydraRevInput": "nixpkgs",
            "depth": 15,
            "branch": "nixpkgs-unstable",
            "flakeRef": "github:NixOS/nixpkgs",
            "flakeOutput": "legacyPackages",
            "failFast": false,
            "arch": "x86_64-linux"
        }"#;
        let cfg = PinConfig::from_json(json).unwrap();
        assert_eq!(cfg.name, "rocm");
        assert_eq!(cfg.packages, vec!["torchWithRocm", "torchvision"]);
        assert!(cfg.wish_packages.is_empty());
        assert!(cfg.consumer_flake_ref.is_none());
        assert!(cfg.consumer_targets.is_empty());
        assert!(cfg.required_consumer_targets.is_empty());
        assert_eq!(cfg.full_attr_prefix(), "python313Packages");
        assert!(cfg.version_constraints.is_empty());
    }

    #[test]
    fn test_deserialize_version_constraints() {
        let json = r#"{
            "name": "cachyos",
            "packages": ["linux-cachyos-latest-lto-zen4"],
            "inputName": "nix-cachyos-kernel",
            "attrPrefix": "packages",
            "pythonPackages": null,
            "caches": ["https://cache.nixos.org"],
            "hydraJobset": "nixpkgs/trunk",
            "hydraUrl": "https://hydra.nixos.org",
            "hydraJobPattern": "{jobset}/packages.{arch}.{pkg}",
            "hydraRevInput": "flake",
            "depth": 15,
            "branch": "main",
            "flakeRef": "github:xddxdd/nix-cachyos-kernel",
            "flakeOutput": "packages",
            "failFast": false,
            "arch": "x86_64-linux",
            "versionConstraints": {
                "linux-cachyos-latest-lto-zen4": {
                    "target": "< 7.0.8",
                    "taints": [">= 7.0.8"]
                }
            }
        }"#;
        let cfg = PinConfig::from_json(json).unwrap();
        let rule = cfg
            .version_constraints
            .get("linux-cachyos-latest-lto-zen4")
            .unwrap();
        assert_eq!(rule.target.as_deref(), Some("< 7.0.8"));
        assert_eq!(rule.taints, vec![">= 7.0.8"]);
        assert_eq!(rule.version_attr, "version");
    }

    #[test]
    fn test_deserialize_wish_packages() {
        let json = r#"{
            "name": "rocm",
            "packages": ["blender"],
            "wishPackages": ["obs-studio-plugins.obs-backgroundremoval"],
            "inputName": "nixpkgs-rocm",
            "attrPrefix": "pkgsRocm",
            "pythonPackages": null,
            "caches": ["https://cache.nixos.org"],
            "hydraJobset": "nixpkgs/trunk",
            "hydraUrl": "https://hydra.nixos.org",
            "hydraJobPattern": "{jobset}/{pkg}.{arch}",
            "hydraRevInput": "nixpkgs",
            "depth": 15,
            "branch": "nixpkgs-unstable",
            "flakeRef": "github:NixOS/nixpkgs",
            "flakeOutput": "legacyPackages",
            "failFast": false,
            "arch": "x86_64-linux"
        }"#;
        let cfg = PinConfig::from_json(json).unwrap();
        assert_eq!(
            cfg.wish_packages,
            vec!["obs-studio-plugins.obs-backgroundremoval"]
        );
    }

    #[test]
    fn test_deserialize_consumer_targets_and_lock_only() {
        let json = r#"{
            "name": "aarch64",
            "packages": ["rauthy"],
            "consumerFlakeRef": ".",
            "consumerTargets": {
                "rauthy": "cachePinTargets.aarch64.rauthy"
            },
            "inputName": "nixpkgs",
            "attrPrefix": "pkgs",
            "pythonPackages": null,
            "caches": ["https://cache.nixos.org"],
            "hydraJobset": "nixpkgs/trunk",
            "hydraUrl": "https://hydra.nixos.org",
            "hydraJobPattern": "{jobset}/{pkg}.{arch}",
            "hydraRevInput": "nixpkgs",
            "depth": 15,
            "branch": "nixos-unstable",
            "flakeRef": "github:NixOS/nixpkgs",
            "flakeOutput": "legacyPackages",
            "failFast": false,
            "arch": "aarch64-linux",
            "lockOnly": true
        }"#;
        let cfg = PinConfig::from_json(json).unwrap();
        assert_eq!(cfg.consumer_flake_ref.as_deref(), Some("."));
        assert_eq!(
            cfg.consumer_targets.get("rauthy").map(String::as_str),
            Some("cachePinTargets.aarch64.rauthy")
        );
        assert!(cfg.lock_only);
    }

    #[test]
    fn test_deserialize_required_consumer_targets() {
        let json = r#"{
            "name": "aarch64",
            "packages": ["rauthy"],
            "consumerFlakeRef": ".",
            "requiredConsumerTargets": {
                "host": "nixosConfigurations.thething.config.system.build.toplevel"
            },
            "inputName": "nixpkgs",
            "attrPrefix": "pkgs",
            "pythonPackages": null,
            "caches": ["https://cache.nixos.org"],
            "hydraJobset": "nixpkgs/trunk",
            "hydraUrl": "https://hydra.nixos.org",
            "hydraJobPattern": "{jobset}/{pkg}.{arch}",
            "hydraRevInput": "nixpkgs",
            "depth": 15,
            "branch": "nixos-unstable",
            "flakeRef": "github:NixOS/nixpkgs",
            "flakeOutput": "legacyPackages",
            "failFast": false,
            "arch": "aarch64-linux"
        }"#;
        let cfg = PinConfig::from_json(json).unwrap();
        assert_eq!(cfg.required_labels(), ["rauthy", "host"]);
        assert_eq!(
            cfg.required_consumer_targets
                .get("host")
                .map(String::as_str),
            Some("nixosConfigurations.thething.config.system.build.toplevel")
        );
    }

    #[test]
    fn test_required_consumer_targets_validate() {
        let base = r#""name":"test","packages":[],"inputName":"nixpkgs","attrPrefix":"pkgs","pythonPackages":null,"caches":[],"hydraJobset":"jobset","hydraUrl":"hydra","hydraJobPattern":"pattern","hydraRevInput":"nixpkgs","depth":1,"branch":"main","flakeRef":"github:NixOS/nixpkgs","flakeOutput":"legacyPackages","failFast":false,"arch":"x86_64-linux""#;
        let missing_consumer =
            format!(r#"{{{base},"requiredConsumerTargets":{{"host":"targets.host"}}}}"#);
        assert!(PinConfig::from_json(&missing_consumer)
            .unwrap_err()
            .to_string()
            .contains("requires consumerFlakeRef"));

        let overlap = format!(
            r#"{{{base},"consumerFlakeRef":".","consumerTargets":{{"host":"targets.package"}},"requiredConsumerTargets":{{"host":"targets.host"}}}}"#
        );
        assert!(PinConfig::from_json(&overlap)
            .unwrap_err()
            .to_string()
            .contains("overlaps"));
    }

    #[test]
    fn consumer_targets_must_cover_tracked_packages() {
        let base = r#""name":"test","packages":["lutris"],"inputName":"nixpkgs","attrPrefix":"pkgs","pythonPackages":null,"caches":[],"hydraJobset":"jobset","hydraUrl":"hydra","hydraJobPattern":"pattern","hydraRevInput":"nixpkgs","depth":1,"branch":"main","flakeRef":"github:NixOS/nixpkgs","flakeOutput":"legacyPackages","failFast":false,"arch":"x86_64-linux""#;
        let missing_ref =
            format!(r#"{{{base},"consumerTargets":{{"lutris":"homeConfigurations.can.lutris"}}}}"#);
        assert!(PinConfig::from_json(&missing_ref)
            .unwrap_err()
            .to_string()
            .contains("consumerFlakeRef"));
        let incomplete = format!(
            r#"{{{base},"consumerFlakeRef":".","consumerTargets":{{"other":"packages.other"}}}}"#
        );
        let error = PinConfig::from_json(&incomplete).unwrap_err().to_string();
        assert!(error.contains("lutris"), "{error}");
        assert!(error.contains("other"), "{error}");
    }

    #[test]
    fn rejects_duplicate_packages_and_wishes() {
        let json = r#"{"name":"test","packages":["lutris"],"wishPackages":["lutris"],"inputName":"nixpkgs","attrPrefix":"pkgs","pythonPackages":null,"caches":[],"hydraJobset":"jobset","hydraUrl":"hydra","hydraJobPattern":"pattern","hydraRevInput":"nixpkgs","depth":1,"branch":"main","flakeRef":"github:NixOS/nixpkgs","flakeOutput":"legacyPackages","failFast":false,"arch":"x86_64-linux"}"#;
        assert!(PinConfig::from_json(json)
            .unwrap_err()
            .to_string()
            .contains("packages and wishPackages overlap"));
    }

    #[test]
    fn rejects_compromised_cache() {
        let json = r#"{"name":"test","packages":[],"inputName":"nixpkgs","attrPrefix":"pkgs","pythonPackages":null,"caches":["https://cache.nixos.org","https://ATTIC.xuyh0120.win/lantian"],"hydraJobset":"jobset","hydraUrl":"hydra","hydraJobPattern":"pattern","hydraRevInput":"nixpkgs","depth":1,"branch":"main","flakeRef":"github:NixOS/nixpkgs","flakeOutput":"legacyPackages","failFast":false,"arch":"x86_64-linux"}"#;
        assert!(PinConfig::from_json(json)
            .unwrap_err()
            .to_string()
            .contains("compromised"));
    }

    #[test]
    fn rejects_compromised_cache_after_url_normalization() {
        for cache in [
            "https://attic%2exuyh0120.win/lantian",
            "https://attic.xuyh0120.win./lantian",
            "https://mirror.ATTIC.xuyh0120.win/lantian",
        ] {
            assert!(is_compromised_cache(cache), "{cache} passed the guard");
        }
        assert!(!is_compromised_cache("https://cache.nixos.org"));
    }
}
