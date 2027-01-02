use crate::ManifestTaskRunIn;

/// Optional defaults applied to tasks defined in this manifest only.
#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestTaskDefaultsConfig {
    /// Optional task execution routing: host, container, or either (default).
    #[serde(default)]
    pub run_in: Option<ManifestTaskRunIn>,
    /// Platform constraint for Oxide placement.
    #[serde(default, deserialize_with = "crate::deserialize_platform")]
    pub platform: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestIsolationConfig {
    /// Paths kept separate for each isolated workspace.
    #[serde(default)]
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, serde::Deserialize, Default, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestIsolationAdoption {
    /// Path to another checked-out repository whose declared isolation paths are adopted.
    pub repo: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestScanOutputFormat {
    Text,
    Markdown,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestPackageManagerConfig {
    /// Preferred JS/TS package manager for built-in test runners.
    #[serde(default)]
    pub js: Option<ManifestJsPackageManager>,
}

#[derive(Debug, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestScanConfig {
    /// Oversized code-file scanner thresholds use code-only lines.
    #[serde(default)]
    pub god_files: Option<ManifestGodFilesConfig>,
    /// Duplicate-block scanner thresholds use normalized code-only line spans.
    #[serde(default)]
    pub duplicate_blocks: Option<ManifestDuplicateBlocksConfig>,
}

/// Oversized code-file scanner thresholds use code-only lines. Without explicit
/// thresholds each file uses its language defaults: typescript/javascript/vue/
/// svelte/python/ruby/php: 800/1400/2400; rust/c/c++/c#/go/java/kotlin/scala/
/// swift: 1000/1800/3000; sql/css/html: 1200/2000/3200; shell/lua: 500/900/1500.
#[derive(Debug, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestGodFilesConfig {
    /// Warning threshold in code-only lines.
    #[serde(default)]
    pub warn: Option<usize>,
    /// High-severity threshold in code-only lines.
    #[serde(default)]
    pub high: Option<usize>,
    /// Critical threshold in code-only lines.
    #[serde(default)]
    pub critical: Option<usize>,
    /// Fail the scan when findings are present.
    #[serde(default)]
    pub fail_on_findings: Option<bool>,
    /// Respect `.gitignore` when collecting files.
    #[serde(default)]
    pub respect_gitignore: Option<bool>,
    /// Include this scanner in `effigy doctor` by default.
    #[serde(default)]
    pub doctor: Option<bool>,
    /// Optional glob overrides for included paths.
    #[serde(default)]
    pub include: Vec<String>,
    /// Optional glob overrides for excluded paths.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Output format for the scan report: text or markdown.
    #[serde(default)]
    pub format: Option<ManifestScanOutputFormat>,
    /// Optional file path to write the scan report to.
    #[serde(default)]
    pub out: Option<String>,
}

/// Duplicate-block scanner thresholds use normalized code-only line spans.
#[derive(Debug, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestDuplicateBlocksConfig {
    /// Warning threshold in normalized code-only lines.
    #[serde(default)]
    pub warn: Option<usize>,
    /// High-severity threshold in normalized code-only lines.
    #[serde(default)]
    pub high: Option<usize>,
    /// Critical threshold in normalized code-only lines.
    #[serde(default)]
    pub critical: Option<usize>,
    /// Minimum repeated occurrences before a block is reported.
    #[serde(default)]
    pub min_occurrences: Option<usize>,
    /// Fail the scan when findings are present.
    #[serde(default)]
    pub fail_on_findings: Option<bool>,
    /// Respect `.gitignore` when collecting files.
    #[serde(default)]
    pub respect_gitignore: Option<bool>,
    /// Keep this opt-in for `effigy doctor` until runtime/noise is validated.
    #[serde(default)]
    pub doctor: Option<bool>,
    /// Optional glob overrides for included paths.
    #[serde(default)]
    pub include: Vec<String>,
    /// Optional glob overrides for excluded paths.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Output format for the scan report: text or markdown.
    #[serde(default)]
    pub format: Option<ManifestScanOutputFormat>,
    /// Optional file path to write the scan report to.
    #[serde(default)]
    pub out: Option<String>,
}

#[derive(Debug, Clone, Copy, serde::Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ManifestJsPackageManager {
    Bun,
    Pnpm,
    Npm,
    Direct,
}

impl ManifestJsPackageManager {
    /// Binary name to look up in `PATH` for this manager.
    ///
    /// Returns `None` for `Direct`, which assumes the runner binary
    /// (`vitest` and friends) is already resolvable without an outer
    /// package-manager invocation.
    pub fn binary_name(self) -> Option<&'static str> {
        match self {
            Self::Bun => Some("bun"),
            Self::Pnpm => Some("pnpm"),
            Self::Npm => Some("npm"),
            Self::Direct => None,
        }
    }

    /// Install command for this manager when Effigy needs to hydrate a
    /// JS workspace before running tools from `node_modules/.bin`.
    pub fn install_command(self) -> Option<&'static str> {
        match self {
            Self::Bun => Some("bun install"),
            Self::Pnpm => Some("pnpm install"),
            Self::Npm => Some("npm install"),
            Self::Direct => None,
        }
    }

    /// Vitest invocation for this manager as a `(command, label)` pair.
    ///
    /// The label is used as stable evidence text in plan output, e.g.
    /// `package_manager.js=pnpm`.
    pub fn vitest_command(self) -> (&'static str, &'static str) {
        match self {
            Self::Bun => ("bun x vitest run", "bun"),
            Self::Pnpm => ("pnpm exec vitest run", "pnpm"),
            Self::Npm => ("npx vitest run", "npm"),
            Self::Direct => ("vitest run", "direct"),
        }
    }
}

/// Env schema resolution for task environments.
#[derive(Debug, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestEnvSchemaConfig {
    /// Enable env schema resolution; `false` skips it unless a command-line schema override is supplied.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Env schema file path relative to the catalog root; defaults to `.env.schema`.
    #[serde(default)]
    pub schema: Option<String>,
    /// Timeout in seconds for commands run by env schema resolution (default 30; minimum 1).
    #[serde(default)]
    pub exec_timeout: Option<u64>,
}
