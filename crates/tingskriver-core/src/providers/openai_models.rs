//! Which OpenAI models the app uses, and what replaces the ones OpenAI shuts
//! down. Saved choices are moved by [`update_config`] (`providers.json`) and
//! [`update_database`] (the older settings tables).
//!
//! Dates, replacements and the source are in `docs/openai-modeller.md`. Only
//! OpenAI's own API is affected: the same model name at another address (Azure,
//! OpenRouter, a local server) is the user's own choice and stays.

use serde_json::Value;
use sqlx::{Row, SqlitePool};

use super::model::{Capability, ProvidersConfig};

pub const DEFAULT_CHAT_MODEL: &str = "gpt-6-luna";
pub const DEFAULT_TRANSCRIPTION_MODEL: &str = "gpt-transcribe";

/// Chat models offered when OpenAI's list cannot be fetched, default first.
pub const CHAT_MODELS: [&str; 3] = [DEFAULT_CHAT_MODEL, "gpt-6.1-terra", "gpt-6.2-sol"];

/// Chat models that are shut down, or will be on 14 January 2027. All of them
/// move to [`DEFAULT_CHAT_MODEL`]. OpenAI recommends larger models for some of
/// them, but an update should not pick a more expensive one for the user; the
/// larger ones are in [`CHAT_MODELS`].
const RETIRED_CHAT: &[&str] = &[
    // 14 January 2027
    "gpt-4o",
    "gpt-4o-2024-08-06",
    "gpt-4o-2024-11-20",
    "gpt-4o-mini",
    "gpt-4o-mini-2024-07-18",
    "gpt-4.1",
    "gpt-4.1-2025-04-14",
    "gpt-4.1-mini",
    "gpt-4.1-mini-2025-04-14",
    // 11 December 2026
    "gpt-5",
    "gpt-5-2025-08-07",
    "gpt-5-mini",
    "gpt-5-mini-2025-08-07",
    "gpt-5-nano",
    "gpt-5-nano-2025-08-07",
    "o3",
    "o3-2025-04-16",
    // 23 October 2026 and earlier
    "gpt-3.5-turbo",
    "gpt-3.5-turbo-0125",
    "gpt-3.5-turbo-1106",
    "gpt-4",
    "gpt-4-0613",
    "gpt-4-0125-preview",
    "gpt-4-1106-preview",
    "gpt-4-turbo",
    "gpt-4-turbo-2024-04-09",
    "gpt-4-turbo-preview",
    "gpt-4-vision-preview",
    "gpt-4.1-nano",
    "gpt-4.1-nano-2025-04-14",
    "gpt-4o-2024-05-13",
    "chatgpt-4o-latest",
    "gpt-5-chat-latest",
    "gpt-5.1-chat-latest",
    "gpt-5.2-chat-latest",
    "gpt-5.3-chat-latest",
    "o1",
    "o1-2024-12-17",
    "o1-mini",
    "o1-mini-2024-09-12",
    "o3-mini",
    "o3-mini-2025-01-31",
    "o4-mini",
    "o4-mini-2025-04-16",
];

/// Transcription models that shut down on 26 February 2027 (the first dated
/// mini snapshot on 20 January).
const RETIRED_TRANSCRIPTION: &[&str] = &[
    "whisper-1",
    "gpt-4o-transcribe",
    "gpt-4o-transcribe-diarize",
    "gpt-4o-mini-transcribe",
    "gpt-4o-mini-transcribe-2025-03-20",
    "gpt-4o-mini-transcribe-2025-12-15",
];

/// The model to use instead of `model`, or `None` when it is not one OpenAI
/// retires (also for an empty choice).
pub fn replacement(capability: Capability, model: &str) -> Option<&'static str> {
    let model = model.trim();
    let listed = |models: &[&str]| models.iter().any(|m| m.eq_ignore_ascii_case(model));
    match capability {
        Capability::Chat => listed(RETIRED_CHAT).then_some(DEFAULT_CHAT_MODEL),
        // The old settings screen offered the chat model gpt-4o for speech.
        Capability::Transcription => (listed(RETIRED_TRANSCRIPTION) || listed(RETIRED_CHAT))
            .then_some(DEFAULT_TRANSCRIPTION_MODEL),
    }
}

/// True for OpenAI's own API, also its regional addresses.
pub fn is_openai_api(base_url: &str) -> bool {
    reqwest::Url::parse(base_url.trim()).is_ok_and(|url| {
        url.host_str()
            .is_some_and(|host| host == "api.openai.com" || host.ends_with(".api.openai.com"))
    })
}

/// `gpt-transcribe` takes a list of languages and answers in plain JSON only,
/// without timestamps or speakers.
pub fn is_text_only_transcription(model: &str) -> bool {
    model
        .trim()
        .eq_ignore_ascii_case(DEFAULT_TRANSCRIPTION_MODEL)
}

/// Models that answer without reasoning when asked to. The others, such as
/// `gpt-6.2-sol`, reject the request.
const REASONING_OPTIONAL: [&str; 5] = [
    "gpt-6-luna",
    "gpt-6.1-terra",
    "gpt-5.6-luna",
    "gpt-5.6-terra",
    "gpt-5.6-sol",
];

/// Room for reasoning on top of the answer, as OpenAI recommends.
const REASONING_RESERVE: u64 = 25_000;

/// Make a chat request acceptable to OpenAI's current models: they reason
/// before they answer, want `max_completion_tokens` instead of `max_tokens`
/// and reject sampling parameters. The limit includes the reasoning, so with a
/// limit the model is asked not to reason, or gets room for it. Other
/// addresses get the body unchanged.
pub fn adapt_chat_body(base_url: &str, body: &mut Value) {
    if !is_openai_api(base_url) {
        return;
    }
    let Some(body) = body.as_object_mut() else {
        return;
    };
    body.remove("temperature");
    body.remove("top_p");
    let Some(mut limit) = body.remove("max_tokens") else {
        return;
    };
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    if REASONING_OPTIONAL
        .iter()
        .any(|m| m.eq_ignore_ascii_case(model.trim()))
    {
        body.insert("reasoning_effort".to_string(), "none".into());
    } else if let Some(answer) = limit.as_u64() {
        limit = (answer + REASONING_RESERVE).into();
    }
    body.insert("max_completion_tokens".to_string(), limit);
}

/// Replace retired models in the provider settings. Returns whether anything
/// changed.
pub fn update_config(config: &mut ProvidersConfig) -> bool {
    let mut changed = false;
    let mut update = |model: &mut Option<String>, capability| {
        if let Some(new) = model.as_deref().and_then(|m| replacement(capability, m)) {
            *model = Some(new.to_string());
            changed = true;
        }
    };
    let mut openai = Vec::new();
    for provider in &mut config.providers {
        if is_openai_api(&provider.base_url) {
            update(&mut provider.chat_model, Capability::Chat);
            update(&mut provider.transcription_model, Capability::Transcription);
            openai.push(provider.id.clone());
        }
    }
    for (function, chain) in &mut config.functions {
        for link in chain {
            if openai.contains(&link.provider) {
                update(&mut link.model, function.capability());
            }
        }
    }
    changed
}

/// Replace retired models in the `settings` and `transcript_settings` tables.
/// Runs at every start: an older version of the app, or an import, can have
/// saved one again. Returns the number of choices changed.
pub async fn update_database(pool: &SqlitePool) -> Result<u32, sqlx::Error> {
    let mut changed = 0;
    let mut tx = pool.begin().await?;

    let row =
        sqlx::query("SELECT provider, model, customOpenAIConfig FROM settings WHERE id = '1'")
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(row) = row {
        let provider: String = row.try_get("provider")?;
        let model: String = row.try_get("model")?;
        let custom: Option<Value> = row
            .try_get::<Option<String>, _>("customOpenAIConfig")?
            .and_then(|json| serde_json::from_str(&json).ok());
        let custom_is_openai = custom
            .as_ref()
            .and_then(|c| c["endpoint"].as_str())
            .is_some_and(is_openai_api);

        if provider == "openai" || (provider == "custom-openai" && custom_is_openai) {
            if let Some(new) = replacement(Capability::Chat, &model) {
                sqlx::query("UPDATE settings SET model = $1 WHERE id = '1'")
                    .bind(new)
                    .execute(&mut *tx)
                    .await?;
                changed += 1;
            }
        }
        if let Some(mut custom) = custom.filter(|_| custom_is_openai) {
            let new = custom["model"]
                .as_str()
                .and_then(|m| replacement(Capability::Chat, m));
            if let Some(new) = new {
                custom["model"] = new.into();
                sqlx::query("UPDATE settings SET customOpenAIConfig = $1 WHERE id = '1'")
                    .bind(custom.to_string())
                    .execute(&mut *tx)
                    .await?;
                changed += 1;
            }
        }
    }

    let transcript: Option<(String, String)> =
        sqlx::query_as("SELECT provider, model FROM transcript_settings WHERE id = '1'")
            .fetch_optional(&mut *tx)
            .await?;
    if let Some((provider, model)) = transcript {
        if provider == "openai" {
            if let Some(new) = replacement(Capability::Transcription, &model) {
                sqlx::query("UPDATE transcript_settings SET model = $1 WHERE id = '1'")
                    .bind(new)
                    .execute(&mut *tx)
                    .await?;
                changed += 1;
            }
        }
    }
    tx.commit().await?;
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::super::model::{
        custom_provider, ChainLink, Function, LOCAL_ID, OPENAI_BASE_URL, OPENAI_ID,
    };
    use super::*;
    use serde_json::json;

    async fn pool(rows: &str) -> SqlitePool {
        // One connection: every connection to ":memory:" is its own database.
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        sqlx::raw_sql(rows).execute(&pool).await.unwrap();
        pool
    }

    async fn summary_model(pool: &SqlitePool) -> String {
        sqlx::query_scalar("SELECT model FROM settings WHERE id = '1'")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn transcript_model(pool: &SqlitePool) -> String {
        sqlx::query_scalar("SELECT model FROM transcript_settings WHERE id = '1'")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[test]
    fn defaults_and_offered_models_are_not_retired() {
        for model in CHAT_MODELS {
            assert_eq!(replacement(Capability::Chat, model), None, "{model}");
        }
        assert_eq!(
            replacement(Capability::Transcription, DEFAULT_TRANSCRIPTION_MODEL),
            None
        );
        let mut config = ProvidersConfig::default();
        assert!(!update_config(&mut config));
        assert_eq!(config, ProvidersConfig::default());
    }

    #[test]
    fn an_empty_or_own_choice_is_left_alone() {
        for model in ["", "  ", "ft:gpt-4o-mini:me::1", "gpt-4o-eu", "llama-3"] {
            assert_eq!(replacement(Capability::Chat, model), None, "{model:?}");
            assert_eq!(
                replacement(Capability::Transcription, model),
                None,
                "{model:?}"
            );
        }
    }

    #[test]
    fn only_openais_own_address_counts() {
        for url in [OPENAI_BASE_URL, "https://eu.api.openai.com/v1/"] {
            assert!(is_openai_api(url), "{url}");
        }
        for url in [
            "",
            "https://openrouter.ai/api/v1",
            "https://me.openai.azure.com/v1",
            "https://api.openai.com.example.dk/v1",
            "https://notapi.openai.com/v1",
            "http://localhost:8000/v1",
        ] {
            assert!(!is_openai_api(url), "{url}");
        }
    }

    #[test]
    fn saved_provider_settings_move_to_the_new_models() {
        let mut config = ProvidersConfig::default();
        let openai = config.provider_mut(OPENAI_ID).unwrap();
        openai.chat_model = Some("gpt-4o-mini".into());
        openai.transcription_model = Some("whisper-1".into());
        let mut router = custom_provider("router", "Router", "https://openrouter.ai/api/v1");
        router.chat_model = Some("gpt-4o".into());
        config.providers.push(router.clone());
        let mut own = custom_provider("own", "Egen", OPENAI_BASE_URL);
        own.chat_model = Some("ft:gpt-4o-mini:me::1".into());
        config.providers.push(own.clone());
        config.functions.insert(
            Function::Summary,
            vec![
                ChainLink::new(OPENAI_ID)
                    .with_model("gpt-4o-2024-11-20")
                    .with_timeout_ms(9_000),
                ChainLink::new("router").with_model("gpt-4o"),
                ChainLink::new(LOCAL_ID),
            ],
        );
        config.functions.insert(
            Function::Transcription,
            vec![
                ChainLink::new(OPENAI_ID).with_model("whisper-1"),
                ChainLink::new(OPENAI_ID),
            ],
        );

        assert!(update_config(&mut config));
        config.validate().unwrap();
        let openai = config.provider(OPENAI_ID).unwrap();
        assert_eq!(openai.chat_model.as_deref(), Some("gpt-6-luna"));
        assert_eq!(
            openai.transcription_model.as_deref(),
            Some("gpt-transcribe")
        );
        assert_eq!(config.provider("router"), Some(&router));
        assert_eq!(config.provider("own"), Some(&own));
        assert_eq!(
            config.chain(Function::Summary),
            [
                ChainLink::new(OPENAI_ID)
                    .with_model("gpt-6-luna")
                    .with_timeout_ms(9_000),
                ChainLink::new("router").with_model("gpt-4o"),
                ChainLink::new(LOCAL_ID),
            ]
        );
        assert_eq!(
            config.chain(Function::Transcription),
            [
                ChainLink::new(OPENAI_ID).with_model("gpt-transcribe"),
                ChainLink::new(OPENAI_ID),
            ],
            "a link without a model keeps following the provider's default"
        );
        assert!(!update_config(&mut config), "a second run changes nothing");
    }

    #[tokio::test]
    async fn saved_old_models_in_the_database_are_replaced_once() {
        let pool = pool(
            "INSERT INTO settings (id, provider, model, whisperModel, openaiApiKey)
             VALUES ('1', 'openai', 'gpt-4o-2024-11-20', 'large-v3', 'sk-fixture');
             INSERT INTO transcript_settings (id, provider, model)
             VALUES ('1', 'openai', 'whisper-1');",
        )
        .await;
        assert_eq!(update_database(&pool).await.unwrap(), 2);
        assert_eq!(summary_model(&pool).await, "gpt-6-luna");
        assert_eq!(transcript_model(&pool).await, "gpt-transcribe");
        let rest: (String, String, String) =
            sqlx::query_as("SELECT provider, whisperModel, openaiApiKey FROM settings")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            rest,
            ("openai".into(), "large-v3".into(), "sk-fixture".into()),
            "nothing but the model changes"
        );
        assert_eq!(update_database(&pool).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn opening_the_database_replaces_a_saved_old_model() {
        use crate::database::manager::DatabaseManager;
        let dir = tempfile::tempdir().unwrap();
        let db = DatabaseManager::open(dir.path()).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO settings (id, provider, model, whisperModel)
             VALUES ('1', 'openai', 'gpt-4o-mini', 'large-v3')",
        )
        .execute(db.pool())
        .await
        .unwrap();
        db.cleanup().await.unwrap();

        let db = DatabaseManager::open(dir.path()).await.unwrap();
        assert_eq!(summary_model(db.pool()).await, "gpt-6-luna");
        db.cleanup().await.unwrap();
    }

    #[tokio::test]
    async fn own_empty_and_other_providers_models_stay_in_the_database() {
        for (provider, model) in [
            ("openai", "ft:gpt-4o-mini:me::1"),
            ("openai", "gpt-6.2-sol"),
            ("openai", ""),
            ("openrouter", "gpt-4o"),
            ("ollama", "gpt-4"),
        ] {
            let pool = pool(&format!(
                "INSERT INTO settings (id, provider, model, whisperModel)
                 VALUES ('1', '{provider}', '{model}', 'large-v3');
                 INSERT INTO transcript_settings (id, provider, model)
                 VALUES ('1', 'parakeet', 'whisper-1');"
            ))
            .await;
            assert_eq!(
                update_database(&pool).await.unwrap(),
                0,
                "{provider} {model}"
            );
            assert_eq!(summary_model(&pool).await, model);
            assert_eq!(transcript_model(&pool).await, "whisper-1");
        }
        let empty = pool("").await;
        assert_eq!(update_database(&empty).await.unwrap(), 0, "no rows");
    }

    #[tokio::test]
    async fn a_custom_service_changes_only_when_it_is_openai() {
        for (endpoint, expected) in [
            ("https://api.openai.com/v1", "gpt-6-luna"),
            ("http://localhost:8000/v1", "gpt-4o"),
        ] {
            let pool = pool(&format!(
                "INSERT INTO settings (id, provider, model, whisperModel, customOpenAIConfig)
                 VALUES ('1', 'custom-openai', 'gpt-4o', 'large-v3',
                 '{{\"endpoint\":\"{endpoint}\",\"apiKey\":null,\"model\":\"gpt-4o\",\"maxTokens\":2048}}');"
            ))
            .await;
            update_database(&pool).await.unwrap();
            assert_eq!(summary_model(&pool).await, expected);
            let json: String = sqlx::query_scalar("SELECT customOpenAIConfig FROM settings")
                .fetch_one(&pool)
                .await
                .unwrap();
            let custom: Value = serde_json::from_str(&json).unwrap();
            assert_eq!(custom["model"], expected);
            assert_eq!(custom["endpoint"], endpoint);
            assert_eq!(custom["maxTokens"], 2048);
        }
    }

    #[test]
    fn chat_parameters_are_adapted_for_openai_only() {
        let original = json!({
            "model": "gpt-6.2-sol", "max_tokens": 100, "temperature": 0.2, "top_p": 0.9
        });
        let mut body = original.clone();
        adapt_chat_body("http://localhost:8000/v1", &mut body);
        assert_eq!(body, original);
        adapt_chat_body(OPENAI_BASE_URL, &mut body);
        assert_eq!(
            body,
            json!({"model": "gpt-6.2-sol", "max_completion_tokens": 25_100})
        );

        let mut body = json!({"model": "gpt-6-luna", "max_tokens": 100});
        adapt_chat_body(OPENAI_BASE_URL, &mut body);
        assert_eq!(
            body,
            json!({
                "model": "gpt-6-luna",
                "max_completion_tokens": 100,
                "reasoning_effort": "none"
            })
        );

        let mut body = json!({"model": "gpt-6-luna"});
        adapt_chat_body(OPENAI_BASE_URL, &mut body);
        assert_eq!(body, json!({"model": "gpt-6-luna"}), "no limit, no change");
    }
}
