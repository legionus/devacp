// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use clap::Parser;

#[test]
fn cli_defaults_and_url_normalization() {
    let cli = ProviderCli::try_parse_from(["devacp-provider-ollama"]).unwrap();
    let cfg = cli.into_config().unwrap();
    assert_eq!(cfg.url, "http://127.0.0.1:11434");
    assert_eq!(cfg.max_steps, 40);
    assert!(cfg.model.is_none());
    assert!(cfg.num_ctx.is_none());
    assert!(cfg.thinking.is_none());

    assert_eq!(
        normalize_ollama_url("https://llm.example.com:8443///").unwrap(),
        "https://llm.example.com:8443"
    );
    assert!(normalize_ollama_url("ftp://127.0.0.1:11434").is_err());
    assert!(normalize_ollama_url("http://").is_err());
    assert!(normalize_ollama_url("http://host with space").is_err());
}

#[test]
fn cli_rejects_invalid_numeric_and_thinking_values() {
    let bad_ctx =
        ProviderCli::try_parse_from(["devacp-provider-ollama", "--num-ctx", "0"]).unwrap();
    assert!(bad_ctx.into_config().is_err());

    let bad_steps =
        ProviderCli::try_parse_from(["devacp-provider-ollama", "--max-steps", "0"]).unwrap();
    assert!(bad_steps.into_config().is_err());

    let bad_temp =
        ProviderCli::try_parse_from(["devacp-provider-ollama", "--temperature", "2.5"]).unwrap();
    assert!(bad_temp.into_config().is_err());

    let bad_think =
        ProviderCli::try_parse_from(["devacp-provider-ollama", "--thinking", "turbo"]).unwrap();
    assert!(bad_think.into_config().is_err());

    let good = ProviderCli::try_parse_from([
        "devacp-provider-ollama",
        "--model",
        "qwen4:35b-a3b",
        "--num-ctx",
        "65536",
        "--thinking",
        "HIGH",
        "--keep-alive",
        "10m",
        "--temperature",
        "0.2",
    ])
    .unwrap()
    .into_config()
    .unwrap();
    assert_eq!(good.model.as_deref(), Some("qwen4:35b-a3b"));
    assert_eq!(good.num_ctx, Some(65_536));
    assert_eq!(good.thinking.as_deref(), Some("high"));
    assert_eq!(good.keep_alive.as_deref(), Some("10m"));
    assert_eq!(good.temperature, Some(0.2));
}

#[test]
fn cli_api_key_env_validation() {
    assert!(is_valid_env_var_name("OLLAMA_API_KEY"));
    assert!(is_valid_env_var_name("_LOCAL_TOKEN"));
    assert!(!is_valid_env_var_name("123BAD"));
    assert!(!is_valid_env_var_name("BAD-NAME"));

    let bad_name =
        ProviderCli::try_parse_from(["devacp-provider-ollama", "--api-key-env", "BAD-KEY"])
            .unwrap();
    assert!(bad_name.into_config().is_err());

    let unset = ProviderCli::try_parse_from([
        "devacp-provider-ollama",
        "--api-key-env",
        "DEVACP_NONEXISTENT_TEST_KEY_99999",
    ])
    .unwrap();
    assert!(unset.into_config().is_err());
}
