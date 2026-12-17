use serde::{Deserialize, Serialize};

/// Soft reach of a file or node without explicit dependency edges.
/// Ordered from softest (`None`) to strictest (`Repo`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Impact {
    #[default]
    None = 0,
    Subtree = 1,
    Repo = 2,
}

/// Stage grouping kind for a file or node.
/// Ordered from softest (`Absorbed`) to strictest (`SelfStage`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum StageKind {
    #[default]
    Absorbed = 0,
    Anchor = 1,
    #[serde(rename = "self")]
    SelfStage = 2,
}

/// Merge strategy for a file or node.
/// Ordered from softest (`Auto`) to strictest (`ManualOnly`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum MergeMode {
    #[default]
    Auto = 0,
    Structural = 1,
    Generated = 2,
    PreserveUser = 3,
    ManualOnly = 4,
}

/// Six base properties plus `adapt_on_manual` describing a file or node policy.
/// Forms a commutative, associative, idempotent join-semilattice under `FilePolicy::join`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilePolicy {
    pub impact: Impact,
    pub stage: StageKind,
    pub merge: MergeMode,
    pub gate: bool,
    pub allow_force: bool,
    pub priority: Option<i32>,
    pub adapt_on_manual: bool,
}

impl Default for FilePolicy {
    fn default() -> Self {
        Self {
            impact: Impact::None,
            stage: StageKind::Absorbed,
            merge: MergeMode::Auto,
            gate: false,
            allow_force: true,
            priority: None,
            adapt_on_manual: false,
        }
    }
}

/// Joins two optional integer priorities: unset yields to any explicit number,
/// and between two explicit numbers the larger (earlier stage) wins.
pub fn join_priority(a: Option<i32>, b: Option<i32>) -> Option<i32> {
    match (a, b) {
        (None, other) | (other, None) => other,
        (Some(x), Some(y)) => Some(x.max(y)),
    }
}

impl FilePolicy {
    /// Returns the explicit priority or `0` when unset.
    pub fn effective_priority(&self) -> i32 {
        self.priority.unwrap_or(0)
    }

    /// Commutative, associative, idempotent join taking the stricter value per field.
    pub fn join(&self, other: &Self) -> Self {
        Self {
            impact: self.impact.max(other.impact),
            stage: self.stage.max(other.stage),
            merge: self.merge.max(other.merge),
            gate: self.gate || other.gate,
            allow_force: self.allow_force && other.allow_force,
            priority: join_priority(self.priority, other.priority),
            adapt_on_manual: self.adapt_on_manual && other.adapt_on_manual,
        }
    }
}

/// Domain file classes (presets) providing shorthand bundles of `FilePolicy` properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileClass {
    Composable,
    StructuralAggregator,
    Cascading,
    Mergeable,
    Atomic,
    Opaque,
}

impl FileClass {
    /// Resolves a preset name; any unknown preset degrades to `Opaque`.
    pub fn from_preset_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "composable" => Self::Composable,
            "structural-aggregator" => Self::StructuralAggregator,
            "cascading" => Self::Cascading,
            "mergeable" => Self::Mergeable,
            "atomic" => Self::Atomic,
            _ => Self::Opaque,
        }
    }

    /// Returns the default `FilePolicy` bundle for this file class.
    pub fn default_policy(&self) -> FilePolicy {
        match self {
            Self::Composable => FilePolicy {
                impact: Impact::None,
                stage: StageKind::Anchor,
                merge: MergeMode::Structural,
                gate: true,
                allow_force: false,
                priority: None,
                adapt_on_manual: false,
            },
            Self::StructuralAggregator => FilePolicy {
                impact: Impact::None,
                stage: StageKind::Absorbed,
                merge: MergeMode::Generated,
                gate: true,
                allow_force: false,
                priority: Some(-10),
                adapt_on_manual: false,
            },
            Self::Cascading => FilePolicy {
                impact: Impact::Repo,
                stage: StageKind::SelfStage,
                merge: MergeMode::ManualOnly,
                gate: true,
                allow_force: false,
                priority: None,
                adapt_on_manual: false,
            },
            Self::Mergeable => FilePolicy {
                impact: Impact::None,
                stage: StageKind::Absorbed,
                merge: MergeMode::Auto,
                gate: false,
                allow_force: true,
                priority: None,
                adapt_on_manual: false,
            },
            Self::Atomic => FilePolicy {
                impact: Impact::None,
                stage: StageKind::SelfStage,
                merge: MergeMode::ManualOnly,
                gate: true,
                allow_force: false,
                priority: None,
                adapt_on_manual: false,
            },
            Self::Opaque => FilePolicy {
                impact: Impact::None,
                stage: StageKind::SelfStage,
                merge: MergeMode::ManualOnly,
                gate: true,
                allow_force: false,
                priority: None,
                adapt_on_manual: false,
            },
        }
    }
}
