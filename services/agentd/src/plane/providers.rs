//! A manifest names a provider table. Its backend selects the wire protocol.
//! Only the key on that table may be sent to its endpoint.

use std::sync::Arc;

use agentplane::model::ModelProvider;
use secrecy::ExposeSecret as _;

use crate::config::ProviderConfig;

/// Build one driver.
///
/// # Errors
///
/// When the backend name is unknown, a required field is missing, or the driver
/// itself refuses to construct. All three are deployment faults.
pub async fn build(name: &str, cfg: &ProviderConfig) -> Result<Arc<dyn ModelProvider>, String> {
    if let Some((field, reason)) = cfg.endpoint_error() {
        return Err(format!("providers.{name}.{field}: {reason}"));
    }
    let key = cfg.api_key.as_ref().map(|key| key.expose_secret());
    let fail = |what: &str| format!("providers.{name}: {what}");

    match cfg.backend.as_str() {
        "anthropic" => {
            let mut d =
                agentplane::model::anthropic::Anthropic::new(key.expect("validated API key"))
                    .map_err(|e| fail(&e.to_string()))?;
            if let Some(base) = &cfg.api_base {
                d = d.base(base.clone());
            }
            Ok(Arc::new(d) as Arc<dyn ModelProvider>)
        }
        "openai" => {
            use agentplane::model::openai::OpenAi;
            let d = if let Some(base) = &cfg.api_base {
                let driver = OpenAi::at(base).map_err(|e| fail(&e.to_string()))?;
                match key {
                    Some(token) => driver.bearer(token),
                    None => driver,
                }
            } else {
                OpenAi::new(key.expect("validated API key")).map_err(|e| fail(&e.to_string()))?
            };
            Ok(Arc::new(d) as Arc<dyn ModelProvider>)
        }
        "gemini" => {
            let mut d = agentplane::model::gemini::Gemini::new(key.expect("validated API key"))
                .map_err(|e| fail(&e.to_string()))?;
            if let Some(base) = &cfg.api_base {
                d = d.base(base.clone());
            }
            Ok(Arc::new(d) as Arc<dyn ModelProvider>)
        }
        // The OpenAI-compatible wire, pointed at something you run. `api_base`
        // is required rather than defaulted: there is no sensible default for
        // "your own server", and guessing one would send prompts somewhere.
        "chat-completions" => {
            let base = cfg.api_base.as_ref().expect("validated endpoint");
            let mut d = agentplane::model::chat_completions::ChatCompletions::new(base.clone())
                .map_err(|e| fail(&e.to_string()))?;
            if let Some(token) = key {
                d = d.bearer(token.to_owned());
            }
            Ok(Arc::new(d) as Arc<dyn ModelProvider>)
        }
        #[cfg(feature = "bedrock")]
        "bedrock" => {
            let region = cfg
                .aws_region
                .as_ref()
                .ok_or_else(|| fail("bedrock needs `aws_region`"))?;
            // Credentials come from the standard AWS chain — IAM role,
            // environment, profile — and deliberately never from agentd.toml.
            let d = agentplane::model::bedrock::Bedrock::from_env(region.clone())
                .await
                .map_err(|e| fail(&e))?;
            Ok(Arc::new(d) as Arc<dyn ModelProvider>)
        }
        #[cfg(not(feature = "bedrock"))]
        "bedrock" => Err(fail(
            "this binary was built without the `bedrock` feature — rebuild agentd with \
             `--features bedrock`, which pulls in the AWS SDK",
        )),
        other => Err(fail(&format!(
            "unknown backend `{other}` — expected one of: anthropic, openai, gemini, \
             chat-completions, bedrock"
        ))),
    }
}

/// Build every configured driver.
///
/// # Errors
///
/// The first driver that cannot be built, naming it.
pub async fn build_all(
    providers: &std::collections::HashMap<String, ProviderConfig>,
) -> Result<Vec<(String, Arc<dyn ModelProvider>)>, String> {
    let mut built = Vec::with_capacity(providers.len());
    for (name, cfg) in providers {
        built.push((name.clone(), build(name, cfg).await?));
    }
    if built.is_empty() {
        return Err(
            "no model provider configured. agentd cannot run an agent without one — \
                    declare at least one [providers.<name>] matching a manifest's `spec.models`."
                .to_owned(),
        );
    }
    Ok(built)
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::SecretString;

    fn cfg(backend: &str, key: &str, base: Option<&str>) -> ProviderConfig {
        ProviderConfig {
            backend: backend.to_owned(),
            api_base: base.map(str::to_owned),
            api_key: (!key.is_empty()).then(|| SecretString::from(key.to_owned())),
            aws_region: None,
        }
    }

    /// Each shipped backend name builds a driver.
    ///
    /// The failure this prevents is a rename in agentplane that leaves a branch
    /// here matching a name nothing produces — discovered at deployment.
    #[tokio::test]
    async fn every_documented_backend_builds() {
        for (backend, base) in [
            ("anthropic", None),
            ("openai", None),
            ("gemini", None),
            ("chat-completions", Some("http://localhost:8000/v1")),
        ] {
            build(backend, &cfg(backend, "k", base))
                .await
                .unwrap_or_else(|e| panic!("{backend} should build: {e}"));
        }
    }

    /// A typo in `backend` is a startup failure that names the alternatives.
    #[tokio::test]
    async fn an_unknown_backend_is_refused() {
        let err = build("x", &cfg("opnai", "k", None))
            .await
            .expect_err("unknown backend");
        assert!(err.contains("unknown backend"), "{err}");
        assert!(
            err.contains("chat-completions"),
            "it lists the options: {err}"
        );
    }

    /// A hosted driver with no key is refused rather than left to 401.
    #[tokio::test]
    async fn a_missing_api_key_is_refused() {
        let err = build("openai", &cfg("openai", "", None))
            .await
            .expect_err("no key");
        assert!(err.contains("api_key"), "{err}");
    }

    /// The self-hosted wire needs somewhere to go, and says so.
    #[tokio::test]
    async fn chat_completions_without_a_base_is_refused() {
        let err = build("local", &cfg("chat-completions", "", None))
            .await
            .expect_err("no base");
        assert!(err.contains("api_base"), "{err}");
    }

    /// A local endpoint may have no key at all — that is not an error.
    #[tokio::test]
    async fn a_keyless_local_endpoint_is_allowed() {
        build(
            "local",
            &cfg("chat-completions", "", Some("http://ollama:11434/v1")),
        )
        .await
        .expect("a local server needs no bearer");
    }

    #[tokio::test]
    async fn responses_accepts_an_explicit_keyless_base_and_rejects_ambiguous_credentials() {
        for base in ["http://localhost:8000", "http://localhost:8000/v1/"] {
            let mut provider = cfg("openai", "", Some(base));
            build("local", &provider).await.unwrap();
            provider.api_key = Some(SecretString::from(" ".to_string()));
            assert!(
                build("local", &provider)
                    .await
                    .unwrap_err()
                    .contains("api_key")
            );
        }
        for base in [
            "",
            "file:///tmp",
            "https://secret@localhost",
            "https://localhost?token=secret",
            "http://localhost/#secret",
        ] {
            let provider = cfg("openai", "k", Some(base));
            let err = build("local", &provider).await.unwrap_err();
            assert!(err.contains("providers.local.api_base") && !err.contains("secret"));
            assert!(!format!("{provider:?}").contains("secret"));
        }
    }

    #[tokio::test]
    async fn responses_sends_only_the_configured_gateway_key() {
        use agentplane::model::{ModelId, Request};
        use axum::{
            Router,
            http::{HeaderMap, StatusCode},
            routing::post,
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (send, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().route(
            "/v1/responses",
            post(move |headers: HeaderMap| async move {
                send.send(headers.get("authorization").cloned()).unwrap();
                StatusCode::BAD_REQUEST
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let model = ModelId::new("openai", "gpt-5");
        let prompt = serde_json::json!("hello");
        for (suffix, key, expected) in [
            ("", "", None),
            ("/v1/", "gateway-key", Some("Bearer gateway-key")),
        ] {
            let driver = build(
                "local",
                &cfg("openai", key, Some(&format!("{base}{suffix}"))),
            )
            .await
            .unwrap();
            let request = Request {
                model: &model,
                prompt: &prompt,
                max_output_tokens: 16,
                reasoning_effort: None,
                reasoning_summary: false,
                schema: None,
                tools: &[],
                exchanges: &[],
                told: &[],
                continuation: None,
                compaction: None,
                stream: None,
                stop: None,
            };
            assert!(driver.complete(request).await.is_err());
            let auth = seen
                .try_recv()
                .expect("the local Responses route receives the request");
            assert_eq!(auth.as_ref().map(|value| value.to_str().unwrap()), expected);
        }
        server.abort();
    }

    /// No providers at all is refused, with the reason.
    #[tokio::test]
    async fn no_providers_is_a_startup_failure() {
        let err = build_all(&std::collections::HashMap::new())
            .await
            .expect_err("no providers");
        assert!(err.contains("no model provider"), "{err}");
    }
}
