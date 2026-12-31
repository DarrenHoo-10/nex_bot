//! Forward-only migration. A watermark is a committed database snapshot, not
//! a count of rows applied; only the target transaction can acknowledge it.
use serde::{Deserialize, Serialize};

mod audit;
mod baseline;
pub mod catalog;
mod command;
mod compare;
mod devices;
mod diag;
mod finalize;
mod handover;
mod host_tables;
mod peer;
mod project;
mod routing;
mod schedule;
mod shadow;
mod target;
pub mod unified_cutover;
pub(crate) use command::COMMAND;
pub(crate) use finalize::SourceScope;
pub mod progress;
pub mod reader;
pub mod snapshot;
pub mod wire;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Core,
    Runtime,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Runtime => "runtime",
        }
    }

    pub fn filename(self) -> &'static str {
        match self {
            Self::Core => "core.db",
            Self::Runtime => "runtime.db",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watermark {
    pub source: Source,
    pub workspace_key: String,
    pub generation: String,
    pub schema_version: i64,
    pub seq: i64,
}

impl std::fmt::Debug for Watermark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watermark")
            .field("source", &self.source)
            .field("schema_version", &self.schema_version)
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}

impl Watermark {
    pub fn valid(&self) -> bool {
        fn hex(s: &str, len: usize) -> bool {
            s.len() == len
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }
        hex(&self.workspace_key, 64)
            && hex(&self.generation, 32)
            && self.schema_version >= 0
            && self.seq >= 0
    }

    pub fn same_stream(&self, other: &Self) -> bool {
        self.valid()
            && other.valid()
            && self.source == other.source
            && self.workspace_key == other.workspace_key
            && self.generation == other.generation
            && self.schema_version == other.schema_version
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub core: Watermark,
    pub runtime: Watermark,
}

impl Checkpoint {
    pub fn valid(&self) -> bool {
        self.core.valid()
            && self.runtime.valid()
            && self.core.source == Source::Core
            && self.runtime.source == Source::Runtime
            && self.core.workspace_key == self.runtime.workspace_key
            && self.core.generation == self.runtime.generation
    }

    pub fn advances(&self, prior: &Self) -> bool {
        self.valid()
            && prior.valid()
            && self.core.same_stream(&prior.core)
            && self.runtime.same_stream(&prior.runtime)
            && self.core.seq >= prior.core.seq
            && self.runtime.seq >= prior.runtime.seq
            && self != prior
    }
}
