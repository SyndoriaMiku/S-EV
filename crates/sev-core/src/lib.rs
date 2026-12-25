//! Vietnamese Telex and VNI engine lib entry.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputMethod {
    #[default]
    Telex,
    Vni,
}

impl InputMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Telex => "Telex",
            Self::Vni => "VNI",
        }
    }
}

pub mod telex;

pub use telex::{PushResult, WordBuffer, is_boundary, is_boundary_for, transform, transform_with};
