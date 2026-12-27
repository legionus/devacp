// SPDX-License-Identifier: GPL-2.0-or-later

mod common;
pub(crate) mod v1;
pub(crate) mod v2;

use crate::acp::AcpVersion;
use crate::acp::elicitation::{ElicitationOutcome, ElicitationRequest, encode_elicitation_outcome};
use crate::acp::rpc::IncomingRpc;
use crate::acp::types::{
    ConfigOptionValue, InitializeResult, McpServerSpec, PermissionOutcome, PermissionRequest,
    PromptBlock, QuotaSnapshot, SessionInitState, SessionReplayFrom, SessionUpdate,
    SetSessionConfigOptionResult, TurnOutcome, V2SessionState,
};
use anyhow::Result;
pub(crate) use common::{
    extract_quota_from_rpc_error, parse_rate_limits_from_value, upsert_rate_limit,
};
use serde_json::Value;

#[derive(Debug)]
pub(crate) enum DecodedIncoming {
    SessionUpdate {
        session_id: Option<String>,
        update: SessionUpdate,
    },
    TurnState {
        session_id: Option<String>,
        state: V2SessionState,
    },
    PermissionRequest {
        rpc_id: Value,
        req: PermissionRequest,
    },
    ElicitationRequest {
        rpc_id: Value,
        req: ElicitationRequest,
    },
    ElicitationComplete {
        elicitation_id: String,
    },
    QuotaStatusUpdate(QuotaSnapshot),
    CancelRequest {
        request_id: Value,
    },
    InvalidIncomingRequest {
        rpc_id: Value,
        code: i64,
        message: String,
    },
    Ignored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcpDialect {
    V1,
    V2,
}

impl AcpDialect {
    pub(crate) fn from_version(version: AcpVersion) -> Self {
        match version {
            AcpVersion::V1 => Self::V1,
            AcpVersion::V2 => Self::V2,
        }
    }

    pub(crate) const fn version(self) -> AcpVersion {
        match self {
            Self::V1 => AcpVersion::V1,
            Self::V2 => AcpVersion::V2,
        }
    }

    pub(crate) fn encode_initialize(self) -> (&'static str, Value) {
        match self {
            Self::V1 => v1::encode_initialize(),
            Self::V2 => v2::encode_initialize(),
        }
    }

    pub(crate) fn decode_initialize(self, val: Value) -> Result<(AcpVersion, InitializeResult)> {
        match self {
            Self::V1 => v1::decode_initialize(val),
            Self::V2 => v2::decode_initialize(val),
        }
    }

    pub(crate) fn encode_authenticate(self, method_id: String) -> (&'static str, Value) {
        match self {
            Self::V1 => v1::encode_authenticate(method_id),
            Self::V2 => v2::encode_authenticate(method_id),
        }
    }

    pub(crate) fn encode_logout(self) -> Option<(&'static str, Value)> {
        match self {
            Self::V1 => None,
            Self::V2 => Some(v2::encode_logout()),
        }
    }

    pub(crate) fn encode_quota_status(self) -> (&'static str, Value) {
        common::encode_quota_status()
    }

    pub(crate) fn decode_quota_status(self, val: Value) -> Result<QuotaSnapshot> {
        common::decode_quota_status(val)
    }

    pub(crate) fn encode_session_new(
        self,
        cwd: String,
        mcp_servers: Vec<McpServerSpec>,
    ) -> (&'static str, Value) {
        match self {
            Self::V1 => v1::encode_session_new(cwd, mcp_servers),
            Self::V2 => v2::encode_session_new(cwd, mcp_servers),
        }
    }

    pub(crate) fn decode_session_new(self, val: Value) -> Result<SessionInitState> {
        match self {
            Self::V1 => v1::decode_session_new(val),
            Self::V2 => v2::decode_session_new(val),
        }
    }

    pub(crate) fn encode_session_load(
        self,
        session_id: String,
        cwd: String,
        mcp_servers: Vec<McpServerSpec>,
    ) -> (&'static str, Value) {
        match self {
            Self::V1 => v1::encode_session_load(session_id, cwd, mcp_servers),
            Self::V2 => v2::encode_session_load(session_id, cwd, mcp_servers),
        }
    }

    pub(crate) fn decode_session_load(
        self,
        requested_session_id: &str,
        val: Value,
    ) -> Result<SessionInitState> {
        match self {
            Self::V1 => v1::decode_session_load(requested_session_id, val),
            Self::V2 => v2::decode_session_load(requested_session_id, val),
        }
    }

    pub(crate) fn encode_session_resume(
        self,
        session_id: String,
        cwd: String,
        mcp_servers: Vec<McpServerSpec>,
        replay_from: Option<SessionReplayFrom>,
    ) -> (&'static str, Value) {
        match self {
            Self::V1 => v1::encode_session_resume(session_id, cwd, mcp_servers),
            Self::V2 => v2::encode_session_resume(session_id, cwd, mcp_servers, replay_from),
        }
    }

    pub(crate) fn decode_session_resume(
        self,
        requested_session_id: &str,
        val: Value,
    ) -> Result<SessionInitState> {
        match self {
            Self::V1 => v1::decode_session_resume(requested_session_id, val),
            Self::V2 => v2::decode_session_resume(requested_session_id, val),
        }
    }

    pub(crate) fn encode_session_delete(self, session_id: String) -> (&'static str, Value) {
        match self {
            Self::V1 => v1::encode_session_delete(session_id),
            Self::V2 => v2::encode_session_delete(session_id),
        }
    }

    pub(crate) fn encode_session_close(self, session_id: String) -> (&'static str, Value) {
        match self {
            Self::V1 => v1::encode_session_close(session_id),
            Self::V2 => v2::encode_session_close(session_id),
        }
    }

    pub(crate) fn encode_session_set_title(
        self,
        session_id: String,
        title: String,
    ) -> (&'static str, Value) {
        match self {
            Self::V1 | Self::V2 => v1::encode_session_set_title(session_id, title),
        }
    }

    pub(crate) fn is_non_blocking_prompt(self) -> bool {
        matches!(self, Self::V2)
    }

    pub(crate) fn encode_prompt(
        self,
        session_id: String,
        prompt: Vec<PromptBlock>,
    ) -> (&'static str, Value) {
        match self {
            Self::V1 => v1::encode_prompt(session_id, prompt),
            Self::V2 => v2::encode_prompt(session_id, prompt),
        }
    }

    pub(crate) fn decode_prompt_ack(self, val: Value) -> Result<Option<String>> {
        match self {
            Self::V1 => Ok(None),
            Self::V2 => v2::decode_prompt_ack(val),
        }
    }

    pub(crate) fn decode_prompt_result(self, val: Value) -> Result<TurnOutcome> {
        match self {
            Self::V1 | Self::V2 => v1::decode_prompt_result(val),
        }
    }

    pub(crate) fn encode_cancel(self, session_id: String) -> (&'static str, Value) {
        match self {
            Self::V1 | Self::V2 => v1::encode_cancel(session_id),
        }
    }

    pub(crate) fn encode_set_mode(
        self,
        session_id: String,
        mode_id: String,
    ) -> (&'static str, Value) {
        match self {
            Self::V1 | Self::V2 => v1::encode_set_mode(session_id, mode_id),
        }
    }

    pub(crate) fn encode_set_model(
        self,
        session_id: String,
        model_id: String,
    ) -> (&'static str, Value) {
        match self {
            Self::V1 | Self::V2 => v1::encode_set_model(session_id, model_id),
        }
    }

    pub(crate) fn encode_set_config_option(
        self,
        session_id: String,
        config_id: String,
        value: ConfigOptionValue,
    ) -> (&'static str, Value) {
        match self {
            Self::V1 | Self::V2 => v1::encode_set_config_option(session_id, config_id, value),
        }
    }

    pub(crate) fn decode_set_config_option(
        self,
        val: Value,
    ) -> Result<SetSessionConfigOptionResult> {
        match self {
            Self::V1 | Self::V2 => v1::decode_set_config_option(val),
        }
    }

    pub(crate) fn encode_permission_outcome(self, outcome: &PermissionOutcome) -> Value {
        match self {
            Self::V1 | Self::V2 => v1::encode_permission_outcome(outcome),
        }
    }

    pub(crate) fn encode_elicitation_outcome(self, outcome: &ElicitationOutcome) -> Value {
        encode_elicitation_outcome(outcome)
    }

    pub(crate) fn decode_incoming(self, rpc: IncomingRpc) -> DecodedIncoming {
        match self {
            Self::V1 => v1::decode_incoming(rpc),
            Self::V2 => v2::decode_incoming(rpc),
        }
    }
}
