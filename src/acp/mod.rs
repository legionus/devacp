// SPDX-License-Identifier: GPL-2.0-or-later

pub mod boot;
pub mod client;
pub mod elicitation;
pub mod launcher;
pub mod rpc;
pub mod types;
pub mod wire;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpVersion {
    V1,
    V2,
}

impl AcpVersion {
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::V1 => 1,
            Self::V2 => 2,
        }
    }

    pub fn from_u32(version: u32) -> Option<Self> {
        match version {
            1 => Some(Self::V1),
            2 => Some(Self::V2),
            _ => None,
        }
    }
}

/// All ACP wire protocol versions supported by this client.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u32] = &[AcpVersion::V1.as_u32(), AcpVersion::V2.as_u32()];
