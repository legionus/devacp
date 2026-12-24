// SPDX-License-Identifier: GPL-2.0-or-later

pub(crate) mod boot;
pub(crate) mod client;
pub(crate) mod elicitation;
pub(crate) mod launcher;
pub(crate) mod rpc;
pub(crate) mod types;
pub(crate) mod wire;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcpVersion {
    V1,
    V2,
}

impl AcpVersion {
    pub(crate) const fn as_u32(self) -> u32 {
        match self {
            Self::V1 => 1,
            Self::V2 => 2,
        }
    }

    pub(crate) fn from_u32(version: u32) -> Option<Self> {
        match version {
            1 => Some(Self::V1),
            2 => Some(Self::V2),
            _ => None,
        }
    }
}

/// All ACP wire protocol versions supported by this client.
pub(crate) const SUPPORTED_PROTOCOL_VERSIONS: &[u32] =
    &[AcpVersion::V1.as_u32(), AcpVersion::V2.as_u32()];
