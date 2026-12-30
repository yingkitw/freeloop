//! `/model` — provider/model switching: arg resolution, background `/models`
//! fetch, numbered choice list, and the switch decision.

use anyhow::{Context, Result, bail};

use crate::config::{AppConfig, Provider};
use crate::provider::LlmClient;
use crate::tui::App;
use crate::tui::app::AgentEvent;
use crate::tui::info::provider_name;

#[derive(Debug)]
pub(super) struct ModelSwitch {
    pub(super) provider: Provider,
    pub(super) model: String,
    pub(super) base_url: String,
    pub(super) api_key: String,
}

/// `/model` args → `Some(switch)` or `None` when called bare (list fetched).
/// Forms: `/model <n>` (pick from the last fetched list),
/// `/model <name>` (same provider, keeps custom `--base-url` and key), or
/// `/model <provider> [name]` (provider default model when name omitted).
pub(super) fn resolve_model_args(args: &[&str], app: &App) -> Result<Option<ModelSwitch>> {
    let cfg = &app.config;
    let Some(first) = args.first() else {
        return Ok(None);
    };
    match (Provider::from_id(first), args.get(1)) {
        (Some(p), name) => {
            model_switch(p, name.copied().unwrap_or_else(|| p.default_model()), cfg).map(Some)
        }
        (None, None) => {
            if let Ok(n) = first.parse::<usize>() {
                return match n.checked_sub(1).and_then(|i| app.model_choices.get(i)) {
                    Some((p, m)) => model_switch(*p, m, cfg).map(Some),
                    None => bail!("no model #{n} — run /model first to fetch the list"),
                };
            }
            Ok(Some(ModelSwitch {
                provider: cfg.provider,
                model: (*first).into(),
                base_url: cfg.base_url.clone(),
                api_key: cfg.api_key.clone(),
            }))
        }
        (None, Some(extra)) => {
            bail!("unexpected argument `{extra}` — usage: /model [n|name|provider name]")
        }
    }
}

/// Spawn the background `/models` fetch for every provider with a resolvable
/// key (current provider keeps its custom base_url). Returns the "fetching…"
/// note, or `None` when the event plumbing isn't wired (tests).
pub(super) fn start_model_fetch(app: &App) -> Option<String> {
    let (rt, tx) = (app.rt.clone()?, app.ev_tx.clone()?);
    let mut targets = Vec::new();
    for p in [
        Provider::Glm,
        Provider::Kimi,
        Provider::Minimax,
        Provider::Vercel,
    ] {
        let (base, key) = if p == app.config.provider {
            (app.config.base_url.clone(), Ok(app.config.api_key.clone()))
        } else {
            (
                app.config.endpoint_for(p),
                AppConfig::resolve_runtime_api_key(p)
                    .map_err(|_| format!("no key — set {}", p.env_var())),
            )
        };
        targets.push((p, base, key));
    }
    rt.spawn(async move {
        let mut results = Vec::new();
        for (p, base, key) in targets {
            let res = match key {
                Err(e) => Err(e),
                Ok(key) => LlmClient::new(base, key, String::new())
                    .list_models()
                    .await
                    .map_err(|e| format!("{e:#}")),
            };
            results.push((p, res));
        }
        let _ = tx.send(AgentEvent::ModelsListed(results));
    });
    Some(format!(
        "model: {} · {} · {}\nfetching model lists…",
        provider_name(app.config.provider),
        app.config.model,
        app.config.base_url
    ))
}

/// Flatten fetch results into numbered `/model <n>` choices (display order).
pub(crate) fn model_choices_from(
    entries: &[(Provider, Result<Vec<String>, String>)],
) -> Vec<(Provider, String)> {
    entries
        .iter()
        .filter_map(|(p, r)| r.as_ref().ok().map(|ms| (p, ms)))
        .flat_map(|(p, ms)| ms.iter().map(move |m| (*p, m.clone())))
        .collect()
}

/// Numbered model list for the transcript: `1. glm-4.6 · glm  ← current`.
/// Per-provider failures render as `provider: <error>` lines.
pub(crate) fn format_model_list(
    entries: &[(Provider, Result<Vec<String>, String>)],
    cfg: &AppConfig,
) -> String {
    let mut out = String::from("available models:");
    let mut n = 0;
    for (p, res) in entries {
        match res {
            Ok(models) if models.is_empty() => {
                out.push_str(&format!(
                    "\n  {}: endpoint returned no models",
                    provider_name(*p)
                ));
            }
            Ok(models) => {
                for m in models {
                    n += 1;
                    let cur = if *p == cfg.provider && m == &cfg.model {
                        "  ← current"
                    } else {
                        ""
                    };
                    out.push_str(&format!("\n  {n}. {m} · {}{cur}", provider_name(*p)));
                }
            }
            Err(e) => out.push_str(&format!("\n  {}: {}", provider_name(*p), e)),
        }
    }
    if n > 0 {
        out.push_str("\ntype a number to switch · type part of a name to filter · /model <n|name>");
    }
    out
}

/// Type-to-filter over the fetched model list: case-insensitive substring
/// match against the model id or the provider name. Returns 0-based indices
/// into `choices` in list order (so the first match is the first listed).
/// Empty input matches nothing — the pending state just shows the full list.
pub(crate) fn model_filter_matches(input: &str, choices: &[(Provider, String)]) -> Vec<usize> {
    let q = input.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    choices
        .iter()
        .enumerate()
        .filter(|(_, (p, m))| {
            m.to_lowercase().contains(&q) || provider_name(*p).to_lowercase().contains(&q)
        })
        .map(|(i, _)| i)
        .collect()
}

/// Status-bar hint for the live model filter (numbers are the original
/// 1-based list numbers, so they double as pick indices). `None` when the
/// input is empty — the transcript list already shows the full choices.
pub(crate) fn format_model_filter_hint(
    input: &str,
    choices: &[(Provider, String)],
    width: usize,
) -> Option<String> {
    if input.trim().is_empty() {
        return None;
    }
    let matches = model_filter_matches(input, choices);
    if width < 48 {
        return Some(if matches.is_empty() {
            "model: no match".into()
        } else {
            format!(
                "model: {} match{}",
                matches.len(),
                if matches.len() == 1 { "" } else { "es" }
            )
        });
    }
    let q = input.trim();
    if matches.is_empty() {
        return Some(format!(
            "model: no match for '{q}' — Enter sends as message"
        ));
    }
    let shown: Vec<String> = matches
        .iter()
        .take(3)
        .map(|&i| format!("{} {}", i + 1, choices[i].1))
        .collect();
    let more = matches.len().saturating_sub(3);
    let list = if more > 0 {
        format!("{} +{more}", shown.join(" · "))
    } else {
        shown.join(" · ")
    };
    Some(format!("model '{q}': {list} — Enter picks first"))
}

/// Same-provider switch keeps the session's base_url + key; a provider switch
/// resets to the provider's default endpoint and re-resolves its key from
/// global config/env (fails fast when the key is missing).
fn model_switch(provider: Provider, model: &str, cfg: &AppConfig) -> Result<ModelSwitch> {
    if provider == cfg.provider {
        return Ok(ModelSwitch {
            provider,
            model: model.into(),
            base_url: cfg.base_url.clone(),
            api_key: cfg.api_key.clone(),
        });
    }
    let api_key = AppConfig::resolve_runtime_api_key(provider)
        .with_context(|| format!("cannot switch to {}", provider_name(provider)))?;
    Ok(ModelSwitch {
        provider,
        model: model.into(),
        base_url: cfg.endpoint_for(provider),
        api_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::tui::app::RunState;

    fn app() -> App {
        let mut app = App::new(AppConfig::test());
        app.state = RunState::Ready;
        app
    }

    #[test]
    fn bare_args_request_a_fetch() {
        let app = app();
        assert!(resolve_model_args(&[], &app).unwrap().is_none());
    }

    #[test]
    fn numeric_pick_resolves_a_listed_choice() {
        let mut app = app();
        // test() provider is Kimi — choice 1 is the current provider: the
        // same-provider branch keeps base_url + key (deterministic, no
        // env/config dependency).
        app.model_choices = vec![
            (Provider::Kimi, "kimi-k2-0905-preview".into()),
            (Provider::Glm, "glm-4.6".into()),
        ];
        let sw = resolve_model_args(&["1"], &app).unwrap().unwrap();
        assert_eq!(sw.provider, Provider::Kimi);
        assert_eq!(sw.model, "kimi-k2-0905-preview");
        assert_eq!(sw.base_url, app.config.base_url);
        assert_eq!(sw.api_key, app.config.api_key);
    }

    #[test]
    fn numeric_pick_rejects_zero_and_out_of_range() {
        let mut app = app();
        app.model_choices = vec![(Provider::Glm, "glm-4.6".into())];
        for bad in ["0", "2"] {
            let err = resolve_model_args(&[bad], &app).unwrap_err().to_string();
            assert!(err.contains("no model"), "`{bad}` → {err}");
        }
    }

    #[test]
    fn plain_name_switches_same_provider_keeping_base_url_and_key() {
        let mut app = app();
        app.config.base_url = "https://custom.example/v1".into();
        app.config.api_key = "k".into();
        let sw = resolve_model_args(&["some-new-model"], &app)
            .unwrap()
            .unwrap();
        assert_eq!(sw.provider, Provider::Kimi);
        assert_eq!(sw.model, "some-new-model");
        assert_eq!(sw.base_url, "https://custom.example/v1");
        assert_eq!(sw.api_key, "k");
    }

    #[test]
    fn same_provider_flag_with_name_is_accepted_not_ambiguous() {
        let app = app();
        // cfg.provider == kimi: `/model kimi extra` is a same-provider model set.
        let sw = resolve_model_args(&["kimi", "extra"], &app)
            .unwrap()
            .unwrap();
        assert_eq!(sw.provider, Provider::Kimi);
        assert_eq!(sw.model, "extra");
    }

    #[test]
    fn unknown_word_with_extra_arg_bails_with_usage() {
        let app = app();
        let err = resolve_model_args(&["foo", "bar"], &app)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unexpected argument"), "{err}");
    }

    #[test]
    fn cross_provider_switch_resolves_default_endpoint() {
        // Cross-provider: endpoint resets to the provider default (z.ai), NOT
        // the session's base_url. The key resolution is ambient (real
        // env/config) — skip when the machine has no GLM key so CI stays green;
        // the endpoint semantics are what this test pins.
        if AppConfig::resolve_runtime_api_key(Provider::Glm).is_err() {
            return;
        }
        let app = app();
        let sw = resolve_model_args(&["glm", "glm-4.6"], &app)
            .unwrap()
            .unwrap();
        assert_eq!(sw.provider, Provider::Glm);
        assert_eq!(sw.model, "glm-4.6");
        assert_eq!(sw.base_url, "https://api.z.ai/api/paas/v4");
    }

    #[test]
    fn cross_provider_without_custom_endpoints_falls_back_to_default() {
        // Same ambient caveat, different pin: a same-provider pick does NOT
        // get the provider default endpoint — it keeps the session base_url.
        if AppConfig::resolve_runtime_api_key(Provider::Glm).is_err() {
            return;
        }
        let mut app = app();
        app.model_choices = vec![(Provider::Glm, "glm-4.6".into())];
        let sw = resolve_model_args(&["1"], &app).unwrap().unwrap();
        assert_eq!(sw.provider, Provider::Glm);
        assert_eq!(sw.base_url, "https://api.z.ai/api/paas/v4");
    }

    fn filter_choices() -> Vec<(Provider, String)> {
        vec![
            (Provider::Kimi, "kimi-k2-0905-preview".into()),
            (Provider::Glm, "glm-4.6".into()),
            (Provider::Glm, "glm-4.5-air".into()),
            (Provider::Minimax, "MiniMax-Text-01".into()),
        ]
    }

    #[test]
    fn filter_matches_model_substring_case_insensitive() {
        let choices = filter_choices();
        assert_eq!(model_filter_matches("4.", &choices), vec![1, 2]);
        // Case-insensitive: MiniMax lists uppercase ids.
        assert_eq!(model_filter_matches("minimax-text", &choices), vec![3]);
        assert_eq!(model_filter_matches("KIMI-K2", &choices), vec![0]);
    }

    #[test]
    fn filter_matches_provider_name_and_no_match_is_empty() {
        let choices = filter_choices();
        // Provider-name match: "glm" hits every glm model.
        assert_eq!(model_filter_matches("glm", &choices), vec![1, 2]);
        assert!(model_filter_matches("claude", &choices).is_empty());
        // Empty/whitespace input filters nothing.
        assert!(model_filter_matches("", &choices).is_empty());
        assert!(model_filter_matches("  ", &choices).is_empty());
    }

    #[test]
    fn filter_hint_numbers_are_original_list_indices() {
        let choices = filter_choices();
        let hint = format_model_filter_hint("4.", &choices, 120).unwrap();
        // 1-based numbers that double as `/model <n>` picks.
        assert!(hint.contains("2 glm-4.6"), "{hint}");
        assert!(hint.contains("3 glm-4.5-air"), "{hint}");
        assert!(hint.contains("Enter picks first"), "{hint}");
    }

    #[test]
    fn filter_hint_truncates_and_reports_no_match() {
        let choices = filter_choices();
        // >3 matches: show three, then `+N`.
        let four = {
            let mut c = filter_choices();
            c.push((Provider::Glm, "glm-4-air".into()));
            c.push((Provider::Glm, "glm-5".into()));
            c
        };
        let hint = format_model_filter_hint("glm", &four, 120).unwrap();
        assert!(hint.contains("+1"), "{hint}");
        // No match names the query and keeps the send-as-message escape.
        let none = format_model_filter_hint("claude", &choices, 120).unwrap();
        assert!(none.contains("no match for 'claude'"), "{none}");
        assert!(none.contains("Enter sends as message"), "{none}");
        // Empty input → no hint (full list is already in the transcript).
        assert!(format_model_filter_hint("", &choices, 120).is_none());
        // Narrow terminal degrades to a count.
        let narrow = format_model_filter_hint("glm", &choices, 40).unwrap();
        assert_eq!(narrow, "model: 2 matches");
    }
}
