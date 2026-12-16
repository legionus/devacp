// SPDX-License-Identifier: GPL-2.0-or-later

pub mod boot;
pub mod client;
pub mod launcher;
pub mod rpc;
pub mod types;
pub mod wire;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpVersion {
    V1,
}

impl AcpVersion {
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::V1 => 1,
        }
    }

    pub fn from_u32(version: u32) -> Option<Self> {
        match version {
            1 => Some(Self::V1),
            _ => None,
        }
    }
}
