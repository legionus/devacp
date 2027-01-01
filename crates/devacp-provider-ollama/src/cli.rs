// SPDX-License-Identifier: GPL-2.0-or-later

//! Command-line configuration for `devacp-provider-ollama`.

use anyhow::{Result, anyhow};
use clap::Parser;
use devacp_common::validate::{
    is_valid_env_var_name, normalize_http_url, validate_no_control_chars, validate_safe_token,
    validate_temperature, validate_thinking_level,
};

pub(crate) const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
pub(crate) const DEFAULT_MAX_STEPS: usize = 40;

#[derive(Debug, Clone, Parser)]
#[command(
    name = "devacp-provider-ollama",
    version,
    about = "Native Ollama ACP v1 provider bridging stdio ACP and HTTP MCP to Ollama /api/*"
)]
pub(crate) struct ProviderCli {
    #[arg(long, default_value = DEFAULT_OLLAMA_URL, env = "DEVACP_OLLAMA_URL")]
    pub url: String,

    #[arg(long, env = "DEVACP_OLLAMA_MODEL")]
    pub model: Option<String>,

    #[arg(long, env = "DEVACP_OLLAMA_NUM_CTX")]
    pub num_ctx: Option<u32>,

    #[arg(long, env = "DEVACP_OLLAMA_THINKING")]
    pub thinking: Option<String>,

    #[arg(long, env = "DEVACP_OLLAMA_KEEP_ALIVE")]
    pub keep_alive: Option<String>,

    #[arg(long, env = "DEVACP_OLLAMA_TEMPERATURE")]
    pub temperature: Option<f32>,

    #[arg(long, default_value_t = DEFAULT_MAX_STEPS, env = "DEVACP_OLLAMA_MAX_STEPS")]
    pub max_steps: usize,

    #[arg(long, env = "DEVACP_OLLAMA_API_KEY_ENV")]
    pub api_key_env: Option<String>,

    #[arg(long, env = "DEVACP_OLLAMA_LOG")]
    pub log_level: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProviderConfig {
    pub url: String,
    pub model: Option<String>,
    pub num_ctx: Option<u32>,
    pub thinking: Option<String>,
    pub keep_alive: Option<String>,
    pub temperature: Option<f32>,
    pub max_steps: usize,
    pub bearer_token: Option<String>,
    pub log_level: Option<String>,
}

pub(crate) fn normalize_ollama_url(raw: &str) -> Result<String> {
    normalize_http_url(raw, "Ollama URL")
}

pub(crate) fn validate_thinking_setting(raw: &str) -> Result<String> {
    validate_thinking_level(raw)
}

impl ProviderCli {
    pub(crate) fn into_config(self) -> Result<ProviderConfig> {
        let url = normalize_ollama_url(&self.url)?;

        let model = match self.model {
            Some(m) => {
                let t = m.trim().to_string();
                if t.is_empty() {
                    None
                } else {
                    validate_no_control_chars(&t, "Ollama model")?;
                    Some(t)
                }
            }
            None => None,
        };

        if let Some(ctx) = self.num_ctx
            && ctx == 0
        {
            return Err(anyhow!("--num-ctx must be greater than 0"));
        }

        let thinking = match self.thinking {
            Some(t) if !t.trim().is_empty() => Some(validate_thinking_setting(&t)?),
            _ => None,
        };

        let keep_alive = match self.keep_alive {
            Some(k) if !k.trim().is_empty() => {
                let t = k.trim().to_string();
                validate_safe_token(&t, "keep-alive")?;
                Some(t)
            }
            _ => None,
        };

        if let Some(temp) = self.temperature {
            validate_temperature(temp, "--temperature")?;
        }

        if self.max_steps == 0 {
            return Err(anyhow!("--max-steps must be greater than 0"));
        }

        let bearer_token = match self.api_key_env {
            Some(var_name) if !var_name.trim().is_empty() => {
                let name = var_name.trim();
                if !is_valid_env_var_name(name) {
                    return Err(anyhow!("Invalid --api-key-env variable name '{name}'"));
                }
                let val = std::env::var(name).map_err(|_| {
                    anyhow!("Environment variable '{name}' specified by --api-key-env is not set")
                })?;
                if val.trim().is_empty() {
                    return Err(anyhow!(
                        "Environment variable '{name}' specified by --api-key-env is empty"
                    ));
                }
                validate_no_control_chars(&val, &format!("value of '{name}'"))?;
                Some(val)
            }
            _ => None,
        };

        Ok(ProviderConfig {
            url,
            model,
            num_ctx: self.num_ctx,
            thinking,
            keep_alive,
            temperature: self.temperature,
            max_steps: self.max_steps,
            bearer_token,
            log_level: self.log_level,
        })
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/provider_ollama_cli.rs"]
mod tests;
