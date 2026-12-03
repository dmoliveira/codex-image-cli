use serde::Serialize;
use std::env;

use crate::{
    cli::{Background, GenerateArgs, Moderation, OutputFormat, Provider, Quality},
    report::AppError,
    BATCH_MODEL, LEGACY_BATCH_MODEL, MODEL,
};

#[derive(Debug, Serialize)]
pub struct Capability {
    pub provider: &'static str,
    pub supported: Vec<&'static str>,
    pub best_effort: Vec<&'static str>,
    pub unsupported: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct ModelCapability {
    pub model: &'static str,
    pub default_for: Vec<&'static str>,
    pub supported_endpoints: Vec<&'static str>,
    pub unsupported_endpoints: Vec<&'static str>,
    pub supported_quality: Vec<&'static str>,
    pub legacy_recovery_only: bool,
}

pub fn model_capabilities() -> Vec<ModelCapability> {
    vec![
        ModelCapability {
            model: MODEL,
            default_for: vec!["generate --provider api", "run direct"],
            supported_endpoints: vec!["/v1/images/generations"],
            unsupported_endpoints: vec!["Batch"],
            supported_quality: vec!["auto", "low", "medium", "high", "xhigh", "max"],
            legacy_recovery_only: false,
        },
        ModelCapability {
            model: BATCH_MODEL,
            default_for: vec!["batch submit", "run batch"],
            supported_endpoints: vec!["/v1/images/generations", "Batch"],
            unsupported_endpoints: Vec::new(),
            supported_quality: vec!["auto", "low", "medium", "high", "xhigh", "max"],
            legacy_recovery_only: false,
        },
        ModelCapability {
            model: LEGACY_BATCH_MODEL,
            default_for: Vec::new(),
            supported_endpoints: vec!["persisted Batch job recovery"],
            unsupported_endpoints: vec!["new Batch submission"],
            supported_quality: vec!["auto", "low", "medium", "high"],
            legacy_recovery_only: true,
        },
    ]
}

pub fn supports_batch_job_model(model: &str) -> bool {
    matches!(model, BATCH_MODEL | LEGACY_BATCH_MODEL)
}

pub fn supports_model_quality(model: &str, quality: Quality) -> bool {
    match model {
        MODEL | BATCH_MODEL => true,
        LEGACY_BATCH_MODEL => !matches!(quality, Quality::XHigh | Quality::Max),
        _ => false,
    }
}

pub fn capabilities() -> Vec<Capability> {
    vec![
        Capability {
            provider: Provider::Codex.as_str(),
            supported: vec!["count=1", "format=png"],
            best_effort: vec!["size", "quality"],
            unsupported: vec!["compression", "background!=auto", "moderation!=auto"],
        },
        Capability {
            provider: Provider::Api.as_str(),
            supported: vec![
                "count=1..4",
                "format=png|jpeg|webp",
                "size",
                "quality",
                "background",
                "compression",
                "moderation",
            ],
            best_effort: Vec::new(),
            unsupported: Vec::new(),
        },
    ]
}

pub fn model(provider: Provider) -> Option<&'static str> {
    match provider {
        Provider::Api => Some(MODEL),
        Provider::Codex => None,
    }
}

pub fn executable() -> String {
    env::var("CODEX_CLI_PATH").unwrap_or_else(|_| "codex".to_owned())
}

pub fn validate(args: &GenerateArgs) -> Result<(), AppError> {
    if args.selected_provider() == Provider::Codex
        && (args.n != 1
            || args.format != OutputFormat::Png
            || matches!(args.quality, Quality::XHigh | Quality::Max)
            || args.compression.is_some()
            || args.background != Background::Auto
            || args.moderation != Moderation::Auto)
    {
        return Err(AppError::usage(
            "codex_provider_constraints",
            "The Codex subscription provider supports one PNG per command; size and low/medium/high quality are best-effort. Use --provider api for xhigh/max quality, other formats, counts, compression, background, or moderation settings.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_match_provider_models() {
        assert_eq!(model(Provider::Api), Some(MODEL));
        assert_eq!(model(Provider::Codex), None);
        assert_eq!(capabilities().len(), 2);
        assert_eq!(model_capabilities().len(), 3);
        assert!(supports_batch_job_model(BATCH_MODEL));
        assert!(supports_batch_job_model(LEGACY_BATCH_MODEL));
        assert!(!supports_batch_job_model(MODEL));
    }
}
