//! What can leave the machine with the current configuration, as rows for the
//! Privatliv page and as text to copy. The AI destinations come from
//! [`super::flows::overview`]; delivery, MCP access, calendar and update check
//! are added here, and so are the services Måling can send a sample to. No
//! addresses, tokens or paths.
//!
//! The rows say what the app does, so the provider chains for meeting
//! transcription and the assistant are left out: nothing runs them yet. A
//! meeting is transcribed by the local model the recorder calls, and there is
//! no assistant. Wiring either chain up must change this file.
use super::flows;
use crate::dictation::settings::DictationSettings;
use crate::mcp::{self, Access};
use crate::providers::{model::LOCAL_ID, Function, ProvidersConfig};
use crate::strings::privacy as text;
use crate::summary::llm_client::LLMProvider;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub function: &'static str,
    pub data: String,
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
    /// A Syv.ai key for dictation is saved.
    pub syv_key: bool,
    /// Ids of the providers with a saved key, which Måling can call.
    pub provider_keys: Vec<String>,
    /// Targets delivery may send to now; empty when delivery is blocked.
    pub delivery: Vec<DeliveryTarget>,
    /// What AI tools may read over MCP; `None` while the access is off.
    pub mcp: Option<(Access, mcp::Settings)>,
    pub calendar: bool,
    pub update_check: bool,
}

/// What an AI tool connected over MCP can read with this access.
fn mcp_data(access: Access, shares: mcp::Settings) -> String {
    if access == Access::Metadata {
        return text::DATA_MCP_METADATA.into();
    }
    let mut parts = vec![text::DATA_MCP_MEETINGS];
    for (shared, part) in [
        (shares.summary, text::DATA_MCP_SUMMARY),
        (shares.notes, text::DATA_MCP_NOTES),
        (shares.transcript, text::DATA_MCP_TRANSCRIPT),
        (
            shares.transcript && shares.participants,
            text::DATA_MCP_SPEAKERS,
        ),
        (access == Access::All, text::DATA_MCP_DICTATIONS),
    ] {
        if shared {
            parts.push(part);
        }
    }
    parts.join(", ")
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

/// The services the user can pick on Måling with this configuration; each is
/// called directly, outside the provider chains. The local models are left out.
fn measurement_rows(sources: &Sources) -> Vec<Row> {
    let mut rows = Vec::new();
    for candidate in crate::measurement::candidates(&sources.config) {
        let Some(provider) = sources.config.provider(&candidate.provider) else {
            continue;
        };
        let has_key = sources.provider_keys.contains(&provider.id);
        if !provider.kind.is_remote()
            || !sources.config.allows(provider)
            || (provider.kind.requires_key() && !has_key)
        {
            continue;
        }
        let row = Row {
            function: text::FUNCTION_MEASUREMENT,
            data: text::DATA_SAMPLE.into(),
            destination: provider.name.clone(),
            leaves: !is_this_machine(&provider.base_url),
        };
        if !rows.contains(&row) {
            rows.push(row);
        }
    }
    rows
}

pub fn rows(sources: &Sources) -> Vec<Row> {
    let mut rows = vec![Row {
        function: text::FUNCTION_TRANSCRIPTION,
        data: text::DATA_AUDIO.into(),
        destination: text::DESTINATION_LOCAL.into(),
        leaves: false,
    }];
    let summary_provider = sources.summary.as_ref().map(|(provider, _)| provider);
    for flow in flows::overview(&sources.config, &sources.dictation, summary_provider) {
        let (function, data, endpoint) = match flow.function {
            Function::Transcription | Function::Assistant => continue,
            // Syv.ai is only called with a key, and also gets the dictionary
            // words as a hint.
            Function::Dictation if flow.provider_id == "syv-ai" => {
                if !sources.syv_key {
                    continue;
                }
                (text::FUNCTION_DICTATION, text::DATA_AUDIO_DICTIONARY, None)
            }
            Function::Dictation => (text::FUNCTION_DICTATION, text::DATA_AUDIO, None),
            Function::DictationPolish => (
                text::FUNCTION_POLISH,
                text::DATA_DICTATED_TEXT,
                Some(sources.dictation.polish_endpoint.as_str()),
            ),
            Function::Summary => (
                text::FUNCTION_SUMMARY,
                text::DATA_SUMMARY,
                sources.summary.as_ref().and_then(|(_, e)| e.as_deref()),
            ),
        };
        let (destination, leaves) = named_provider(&flow.provider_id, endpoint);
        let row = Row {
            function,
            data: data.into(),
            destination,
            leaves,
        };
        if !rows.contains(&row) {
            rows.push(row);
        }
    }
    rows.extend(measurement_rows(sources));
    for target in &sources.delivery {
        rows.push(Row {
            function: text::FUNCTION_DELIVERY,
            data: text::DATA_DELIVERY.into(),
            destination: if target.folder {
                format!("{} ({})", target.name, text::DELIVERY_FOLDER)
            } else {
                target.name.clone()
            },
            // A chosen folder can be a network share or a synced folder.
            leaves: true,
        });
    }
    // The AI tool is the user's choice and may send what it reads to its maker.
    if let Some((access, shares)) = sources.mcp {
        if access != Access::Off {
            rows.push(Row {
                function: text::FUNCTION_MCP,
                data: mcp_data(access, shares),
                destination: text::DESTINATION_MCP.into(),
                leaves: true,
            });
        }
    }
    if sources.calendar {
        rows.push(Row {
            function: text::FUNCTION_CALENDAR,
            data: text::DATA_CALENDAR.into(),
            destination: text::DESTINATION_CALENDAR.into(),
            leaves: true,
        });
    }
    if sources.update_check {
        rows.push(Row {
            function: text::FUNCTION_UPDATES,
            data: text::DATA_UPDATES.into(),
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
    let (syv_key, provider_keys, calendar) = tokio::task::spawn_blocking(move || {
        (
            crate::dictation::secrets::syv_key().is_some(),
            ids.into_iter().filter(|id| service.has_key(id)).collect(),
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
    let access = mcp::Reader::new(pool.clone())
        .access()
        .await
        .map_err(|_| failed())?;
    let mcp = match access {
        Access::Off => None,
        _ => Some((access, mcp::settings(pool).await.map_err(|_| failed())?)),
    };
    Ok(Sources {
        mcp,
        config,
        dictation,
        summary,
        syv_key,
        provider_keys,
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
        assert!(
            copied.contains("Diktering: Lyd og ordbog → Syv.ai"),
            "{copied}"
        );

        // Kun lokal removes every AI destination again.
        cloud.config.local_only = true;
        assert!(rows(&cloud)
            .iter()
            .all(|r| !["Syv.ai", "Anthropic"].contains(&r.destination.as_str())));
    }

    #[test]
    fn a_missing_key_and_local_addresses_are_not_shown_as_leaving() {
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
        let shown = rows(&sources);
        assert!(shown.iter().all(|r| !r.leaves), "{shown:?}");
        sources.summary = Some((LLMProvider::Ollama, Some("http://gpu.example:11434".into())));
        assert!(rows(&sources)
            .iter()
            .any(|r| r.destination == "Ollama" && r.leaves));
    }

    #[test]
    fn mcp_access_is_shown_as_leaving_with_what_is_shared() {
        let mut sources = Sources {
            mcp: Some((
                Access::Marked,
                mcp::Settings {
                    enabled: true,
                    transcript: true,
                    ..Default::default()
                },
            )),
            ..Default::default()
        };
        let shown = rows(&sources);
        let row = shown.iter().find(|r| r.function == text::FUNCTION_MCP);
        let row = row.expect("MCP row");
        assert!(row.leaves);
        assert_eq!(row.data, "Mødeoplysninger, transskript");
        assert!(!as_text(&shown, true, false).contains(text::FLOWS_NOTHING_LEAVES));

        sources.mcp = sources.mcp.map(|(_, shares)| (Access::Metadata, shares));
        assert!(rows(&sources)
            .iter()
            .any(|r| r.data == text::DATA_MCP_METADATA));
        sources.mcp = None;
        assert!(rows(&sources).iter().all(|r| !r.leaves));
    }

    /// Måling uploads the user's sample to the service they pick, also when
    /// everything else is local.
    #[test]
    fn measurement_shows_the_services_it_can_call() {
        use crate::providers::model::{custom_provider, OPENAI_ID};
        let mut sources = Sources::default();
        assert!(rows(&sources).iter().all(|r| !r.leaves));

        sources.provider_keys = vec![OPENAI_ID.into()];
        // Custom endpoints work without a key, here on this machine.
        let mut own = custom_provider("egen", "Egen server", "http://127.0.0.1:9000/v1");
        own.transcription_model = Some("whisper".into());
        sources.config.providers.push(own);
        let shown = rows(&sources);
        let measured: Vec<_> = destinations(&shown)
            .into_iter()
            .filter(|(function, ..)| *function == text::FUNCTION_MEASUREMENT)
            .map(|(_, destination, leaves)| (destination, leaves))
            .collect();
        assert_eq!(measured, [("OpenAI", true), ("Egen server", false)]);
        assert!(!as_text(&shown, false, false).contains(text::FLOWS_NOTHING_LEAVES));

        sources.config.local_only = true;
        assert!(rows(&sources)
            .iter()
            .all(|r| r.function != text::FUNCTION_MEASUREMENT));
    }

    /// The default chains name Syv.ai for meeting transcription, but the app
    /// transcribes meetings on the machine and has no assistant.
    #[test]
    fn provider_chains_nothing_runs_are_not_shown() {
        let shown = rows(&Sources {
            dictation: DictationSettings {
                enabled: false,
                ..Default::default()
            },
            syv_key: true,
            ..Default::default()
        });
        assert_eq!(
            destinations(&shown),
            [(text::FUNCTION_TRANSCRIPTION, text::DESTINATION_LOCAL, false)]
        );
    }
}
