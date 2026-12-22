//! What can leave the machine with the current configuration, as rows for the
//! Privatliv page and as text to copy. The AI destinations come from
//! [`super::flows::overview`]; delivery, calendar and update check are added
//! here. No addresses, tokens or paths.
use super::flows::{self, DataKind};
use crate::dictation::{logic::engine::EnginePreference, settings::DictationSettings};
use crate::providers::{model::LOCAL_ID, Function, ProvidersConfig};
use crate::strings::privacy as text;
use crate::summary::llm_client::LLMProvider;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub function: &'static str,
    pub data: &'static str,
    pub destination: String,
    pub leaves: bool,
}

/// A configured delivery target, without its address.
#[derive(Clone, Debug)]
pub struct DeliveryTarget {
    pub name: String,
    /// A folder the user chose; it may be on this machine.
    pub folder: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Sources {
    pub config: ProvidersConfig,
    pub dictation: DictationSettings,
    /// The selected summary provider and its address, if it has one.
    pub summary: Option<(LLMProvider, Option<String>)>,
    /// Providers with a saved key.
    pub keys: HashSet<String>,
    /// A Syv.ai key for dictation is saved.
    pub syv_key: bool,
    /// Targets delivery may send to now; empty when delivery is blocked.
    pub delivery: Vec<DeliveryTarget>,
    pub calendar: bool,
    pub update_check: bool,
}

/// Whether an address points at this machine.
fn is_this_machine(address: &str) -> bool {
    reqwest::Url::parse(address).is_ok_and(|url| {
        url.host_str().is_some_and(|host| {
            let host = host.trim_start_matches('[').trim_end_matches(']');
            host == "localhost"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
    })
}

/// Name and whether it leaves, for the providers named by the summary and
/// dictation settings rather than by a provider chain.
fn named_provider(id: &str, endpoint: Option<&str>) -> (String, bool) {
    let endpoint = endpoint.map(str::trim).filter(|e| !e.is_empty());
    let local_endpoint = endpoint.is_some_and(is_this_machine);
    match id {
        LOCAL_ID => (text::DESTINATION_LOCAL.into(), false),
        "syv-ai" => ("Syv.ai".into(), true),
        // Ollama's default address is this machine.
        "ollama" => (
            "Ollama".into(),
            endpoint.is_some_and(|e| !is_this_machine(e)),
        ),
        "openai" => ("OpenAI".into(), true),
        "claude" => ("Anthropic".into(), true),
        "groq" => ("Groq".into(), true),
        "openrouter" => ("OpenRouter".into(), true),
        _ => (text::DESTINATION_CUSTOM.into(), !local_endpoint),
    }
}

pub fn rows(sources: &Sources) -> Vec<Row> {
    let config = &sources.config;
    let mut rows: Vec<Row> = Vec::new();
    let summary_provider = sources.summary.as_ref().map(|(provider, _)| provider);
    for flow in flows::overview(config, &sources.dictation, summary_provider) {
        let chain = matches!(
            flow.function,
            Function::Transcription | Function::Assistant
        );
        let (destination, leaves) = if chain {
            let Some(provider) = config.provider(&flow.provider_id) else {
                continue;
            };
            // Without its key such a provider is never called.
            if provider.kind.requires_key() && !sources.keys.contains(&provider.id) {
                continue;
            }
            if flow.remote {
                (provider.name.clone(), !is_this_machine(&provider.base_url))
            } else {
                (text::DESTINATION_LOCAL.into(), false)
            }
        } else {
            if flow.function == Function::Dictation
                && flow.provider_id == "syv-ai"
                && !sources.syv_key
            {
                continue;
            }
            let endpoint = match flow.function {
                Function::Summary => sources.summary.as_ref().and_then(|(_, e)| e.as_deref()),
                Function::DictationPolish => Some(sources.dictation.polish_endpoint.as_str()),
                _ => None,
            };
            named_provider(&flow.provider_id, endpoint)
        };
        let (function, data) = match flow.function {
            Function::Transcription => (text::FUNCTION_TRANSCRIPTION, text::DATA_AUDIO),
            Function::Dictation => {
                // Syv.ai also gets the dictionary words as a hint.
                let cloud = flow.data == DataKind::Audio
                    && flow.remote
                    && EnginePreference::parse(&sources.dictation.engine) == EnginePreference::Auto;
                (
                    text::FUNCTION_DICTATION,
                    if cloud {
                        text::DATA_AUDIO_DICTIONARY
                    } else {
                        text::DATA_AUDIO
                    },
                )
            }
            Function::DictationPolish => (text::FUNCTION_POLISH, text::DATA_DICTATED_TEXT),
            Function::Summary => (text::FUNCTION_SUMMARY, text::DATA_SUMMARY),
            Function::Assistant => (text::FUNCTION_ASSISTANT, text::DATA_TEXT),
        };
        let row = Row {
            function,
            data,
            destination,
            leaves,
        };
        if !rows.contains(&row) {
            rows.push(row);
        }
    }
    for target in &sources.delivery {
        rows.push(Row {
            function: text::FUNCTION_DELIVERY,
            data: text::DATA_DELIVERY,
            destination: if target.folder {
                format!("{} ({})", target.name, text::DELIVERY_FOLDER)
            } else {
                target.name.clone()
            },
            // A chosen folder can be a network share or a synced folder.
            leaves: true,
        });
    }
    if sources.calendar {
        rows.push(Row {
            function: text::FUNCTION_CALENDAR,
            data: text::DATA_CALENDAR,
            destination: text::DESTINATION_CALENDAR.into(),
            leaves: true,
        });
    }
    if sources.update_check {
        rows.push(Row {
            function: text::FUNCTION_UPDATES,
            data: text::DATA_UPDATES,
            destination: text::DESTINATION_UPDATES.into(),
            leaves: true,
        });
    }
    rows
}

/// Read the current configuration. `delivery` is the app's queue, if open.
pub async fn gather(
    dir: &Path,
    pool: &sqlx::SqlitePool,
    delivery: Option<&crate::delivery::Delivery>,
    update_check: bool,
) -> Result<Sources, String> {
    use crate::database::repositories::setting::SettingsRepository;
    let failed = || text::FLOWS_FAILED.to_string();
    let service = crate::providers::ProviderService::new(
        dir,
        Arc::new(crate::providers::secrets::CredentialManager),
    );
    let saved_dictation = crate::providers::service::dictation_settings(dir).await;
    let dictation = saved_dictation.clone().unwrap_or_default();
    let config = service
        .load_or_migrate(Some(pool), saved_dictation.as_ref())
        .await?;
    let summary = match SettingsRepository::get_model_config(pool)
        .await
        .map_err(|_| failed())?
    {
        Some(setting) => {
            let provider = LLMProvider::from_str(&setting.provider).map_err(|_| failed())?;
            let endpoint = match provider {
                LLMProvider::Ollama => setting.ollama_endpoint,
                LLMProvider::CustomOpenAI => SettingsRepository::get_custom_openai_config(pool)
                    .await
                    .map_err(|_| failed())?
                    .map(|config| config.endpoint),
                _ => None,
            };
            Some((provider, endpoint))
        }
        None => Some((LLMProvider::BuiltInAI, None)),
    };
    let ids: Vec<String> = config.providers.iter().map(|p| p.id.clone()).collect();
    let (keys, syv_key, calendar) = tokio::task::spawn_blocking(move || {
        let keys: HashSet<String> = ids.into_iter().filter(|id| service.has_key(id)).collect();
        (
            keys,
            crate::dictation::secrets::syv_key().is_some(),
            matches!(crate::calendar::IcsAddress::load(), Ok(Some(_))),
        )
    })
    .await
    .map_err(|_| failed())?;
    let mut targets = Vec::new();
    if let Some(delivery) = delivery {
        if delivery.check_policy().await.is_ok() {
            targets = delivery
                .targets()
                .await
                .map_err(|_| failed())?
                .into_iter()
                .map(|target| DeliveryTarget {
                    folder: matches!(
                        target.destination,
                        crate::delivery::Destination::Folder { .. }
                    ),
                    name: target.name,
                })
                .collect();
        }
    }
    Ok(Sources {
        config,
        dictation,
        summary,
        keys,
        syv_key,
        delivery: targets,
        calendar,
        update_check,
    })
}

/// The overview as plain text for the clipboard.
pub fn as_text(rows: &[Row], local_only: bool, private: bool) -> String {
    let mut out = vec![text::FLOWS_HEADING.to_string()];
    if local_only {
        out.push(crate::strings::LOCAL_ONLY_ENABLED.to_string());
    }
    if private {
        out.push(text::PRIVATE_ON.to_string());
    }
    for (leaves, title) in [(true, text::LEAVES), (false, text::STAYS)] {
        let group: Vec<_> = rows.iter().filter(|row| row.leaves == leaves).collect();
        if group.is_empty() {
            continue;
        }
        out.push(String::new());
        out.push(format!("{title}:"));
        out.extend(
            group
                .iter()
                .map(|row| format!("- {}: {} → {}", row.function, row.data, row.destination)),
        );
    }
    if !rows.iter().any(|row| row.leaves) {
        out.push(String::new());
        out.push(text::FLOWS_NOTHING_LEAVES.to_string());
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::ChainLink;

    fn destinations(rows: &[Row]) -> Vec<(&str, &str, bool)> {
        rows.iter()
            .map(|r| (r.function, r.destination.as_str(), r.leaves))
            .collect()
    }

    #[test]
    fn two_configurations_give_two_overviews() {
        let local = Sources {
            summary: Some((LLMProvider::BuiltInAI, None)),
            dictation: DictationSettings {
                enabled: true,
                engine: "local".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let local_rows = rows(&local);
        assert!(local_rows.iter().all(|r| !r.leaves), "{local_rows:?}");
        assert!(as_text(&local_rows, false, false).contains(text::FLOWS_NOTHING_LEAVES));

        let mut cloud = local.clone();
        cloud.dictation.engine = "auto".into();
        cloud.syv_key = true;
        cloud.keys.insert("openai".into());
        cloud
            .config
            .functions
            .insert(Function::Assistant, vec![ChainLink::new("openai")]);
        cloud.summary = Some((LLMProvider::Claude, None));
        cloud.calendar = true;
        cloud.update_check = true;
        cloud.delivery = vec![DeliveryTarget {
            name: "Arkiv".into(),
            folder: true,
        }];
        let cloud_rows = rows(&cloud);
        for expected in [
            (text::FUNCTION_DICTATION, "Syv.ai", true),
            (text::FUNCTION_ASSISTANT, "OpenAI", true),
            (text::FUNCTION_SUMMARY, "Anthropic", true),
            (text::FUNCTION_DELIVERY, "Arkiv (mappe)", true),
            (text::FUNCTION_UPDATES, "GitHub", true),
        ] {
            assert!(
                destinations(&cloud_rows).contains(&expected),
                "{expected:?} missing in {cloud_rows:?}"
            );
        }
        let copied = as_text(&cloud_rows, false, false);
        assert!(copied.contains("Diktering: Lyd og ordbog → Syv.ai"), "{copied}");

        // Kun lokal removes every AI destination again.
        cloud.config.local_only = true;
        assert!(rows(&cloud)
            .iter()
            .all(|r| !["Syv.ai", "OpenAI", "Anthropic"].contains(&r.destination.as_str())));
    }

    #[test]
    fn missing_keys_and_local_addresses_are_not_shown_as_leaving() {
        let mut sources = Sources {
            summary: Some((
                LLMProvider::CustomOpenAI,
                Some("http://127.0.0.1:1234/v1".into()),
            )),
            dictation: DictationSettings {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        };
        sources
            .config
            .functions
            .insert(Function::Assistant, vec![ChainLink::new("openai")]);
        let shown = rows(&sources);
        assert!(shown.iter().all(|r| !r.leaves), "{shown:?}");
        sources.summary = Some((LLMProvider::Ollama, Some("http://gpu.example:11434".into())));
        assert!(rows(&sources)
            .iter()
            .any(|r| r.destination == "Ollama" && r.leaves));
    }
}
