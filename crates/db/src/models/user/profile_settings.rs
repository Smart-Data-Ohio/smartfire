//! Assignments made by Users::ProfilesController, including the model normalizers.
use crate::{CachedStatements, Result, Tx};
use campfire_richtext::ruby::{is_blank, strip};
use rails_compat::unicode;
use serde_json::{Map, Value};

pub const INBOX_KEYS: &[&str] = &[
    "github_review_requests",
    "agent_approvals",
    "event_reminders",
    "huddle_invitations",
];

#[derive(Clone, Default)]
pub struct Changes {
    pub theme: Option<String>,
    pub text_size: Option<String>,
    pub time_zone: Option<String>,
    pub voice_mode: Option<String>,
    pub push_to_talk_key: Option<String>,
    pub github_login: Option<String>,
    pub inbox_preferences: Option<Value>,
    pub appearance_preferences: Option<Value>,
}

pub fn zone_identifier(stored: &str) -> Option<String> {
    crate::slash_commands::time_parser::known_zone(stored)?
        .iana_name()
        .map(str::to_owned)
}

#[derive(Clone)]
pub struct Appearance {
    pub theme: String,
    pub text_size: String,
    pub time_zone: Option<String>,
    pub appearance_preferences: Option<Value>,
}
pub fn appearance(conn: &rusqlite::Connection, user: i64) -> Result<Appearance> {
    Ok(conn.query_row_cached(
        "SELECT theme,text_size,time_zone,appearance_preferences FROM users WHERE id=?",
        [user],
        |r| {
            Ok(Appearance {
                theme: r.get(0)?,
                text_size: r.get(1)?,
                time_zone: r.get(2)?,
                appearance_preferences: r
                    .get::<_, Option<String>>(3)?
                    .map(|raw| {
                        serde_json::from_str(&raw).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                3,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })
                    })
                    .transpose()?,
            })
        },
    )?)
}

/// Run inside the same writer transaction as core profile, security and attachment changes.
/// Validation also examines unchanged settings, as User#save does in Rails.
pub fn update(tx: &Tx<'_>, user: i64, changes: Changes) -> Result<()> {
    let appearance = changes
        .appearance_preferences
        .map(|patch| merge_appearance(tx, user, patch))
        .transpose()?;
    let mut attrs = Map::new();
    for (key, value) in [
        ("theme", changes.theme),
        ("text_size", changes.text_size),
        ("voice_mode", changes.voice_mode),
    ] {
        if let Some(value) = value {
            attrs.insert(key.into(), Value::String(value));
        }
    }
    // Zone writes and the explicit-choice marker use WS9 UserChanges before this writer.
    if let Some(key) = changes.push_to_talk_key {
        let key = strip(&key);
        attrs.insert(
            "push_to_talk_key".into(),
            if is_blank(key) {
                Value::Null
            } else {
                Value::String(key.into())
            },
        );
    }
    if let Some(login) = changes.github_login {
        let accounts: Vec<(String, Option<String>)> = crate::sql::query_all(
            tx.conn(),
            "SELECT github_login,disconnected_reason FROM github_connected_accounts WHERE user_id=?",
            [user],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let verified_login = accounts
            .iter()
            .find(|(_, reason)| reason.as_deref().is_none_or(is_blank))
            .map(|(login, _)| unicode::downcase(strip(login)));
        let login = unicode::downcase(strip(&login));
        let login = (!is_blank(&login)).then_some(login);
        let previous: Option<String> =
            tx.conn()
                .query_row("SELECT github_login FROM users WHERE id=?", [user], |row| {
                    row.get(0)
                })?;
        if login != previous && verified_login.is_some() && login != verified_login {
            let mut errors = crate::Errors::default();
            errors.add("github_login", "is set by your linked GitHub account");
            return Err(crate::Error::RecordInvalid(errors));
        }
        attrs.insert(
            "github_login".into(),
            login.map(Value::String).unwrap_or(Value::Null),
        );
    }

    if let Some(preferences) = changes.inbox_preferences {
        let raw: Option<String> = tx.conn().query_row(
            "SELECT inbox_preferences FROM users WHERE id=?",
            [user],
            |r| r.get(0),
        )?;
        let mut existing = raw
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        let value = if let Some(preferences) = preferences.as_object() {
            for (key, value) in preferences {
                if INBOX_KEYS.contains(&key.as_str())
                    || crate::models::notification_policy::NOTIFICATION_PREFERENCE_KEYS
                        .contains(&key.as_str())
                {
                    existing.insert(key.clone(), value.clone());
                }
            }
            Value::Object(existing)
        } else if preferences.is_null() {
            existing.retain(|key, _| key == "settings_revision");
            Value::Object(existing)
        } else {
            preferences
        };
        attrs.insert(
            "inbox_preferences".into(),
            Value::String(serde_json::to_string(&value).expect("JSON preferences")),
        );
    }
    crate::slash_commands::user_settings::update(tx, user, Value::Object(attrs))?;
    if let Some(appearance) = appearance {
        tx.conn().execute(
            "UPDATE users SET appearance_preferences=? WHERE id=?",
            rusqlite::params![appearance, user],
        )?;
    }
    Ok(())
}

fn merge_appearance(tx: &Tx<'_>, user: i64, patch: Value) -> Result<String> {
    let patch = patch
        .as_object()
        .ok_or_else(|| appearance_error("must be a JSON object".into()))?;
    let previous = appearance(tx.conn(), user)?
        .appearance_preferences
        .unwrap_or_else(|| serde_json::json!({"version":1}));
    let preserved = previous.as_object().cloned().unwrap_or_default();
    let mut merged = preserved.clone();
    let effective_version = patch
        .get("version")
        .or_else(|| preserved.get("version"))
        .and_then(Value::as_u64);
    let migrating_legacy = effective_version == Some(1)
        && !patch.contains_key("tokens")
        && (patch.contains_key("lightTokens") || patch.contains_key("darkTokens"))
        && matches!(merged.get("tokens"), Some(Value::Object(_)));
    if migrating_legacy
        && let Some(Value::Object(legacy)) = merged.remove("tokens")
        && !legacy.is_empty()
    {
        let scope = legacy_token_scope(&legacy);
        for (key, in_scope) in [
            (
                "lightTokens",
                matches!(scope, LegacyTokenScope::Light | LegacyTokenScope::Both),
            ),
            (
                "darkTokens",
                matches!(scope, LegacyTokenScope::Dark | LegacyTokenScope::Both),
            ),
        ] {
            if in_scope && !patch.contains_key(key) {
                let mut migrated = legacy.clone();
                if let Some(Value::Object(existing)) = merged.get(key) {
                    for (token, colour) in existing {
                        migrated.insert(token.clone(), colour.clone());
                    }
                }
                merged.insert(key.into(), Value::Object(migrated));
            }
        }
    }
    for (key, value) in patch {
        if value.is_null() && key != "version" {
            merged.remove(key);
        } else {
            merged.insert(key.clone(), value.clone());
        }
    }
    let merged = Value::Object(merged);
    validate_appearance_preserving(&merged, &preserved)?;
    Ok(serde_json::to_string(&merged).expect("JSON appearance"))
}

/// Settings and notification counts share the persisted activity counter. Keep ordering
/// metadata out of the legacy preferences JSON; request bodies cannot assign the counter.
pub fn bump_revision(tx: &Tx<'_>, user: i64) -> Result<()> {
    tx.conn().execute(
        "UPDATE users SET activity_revision=activity_revision+1 WHERE id=?",
        [user],
    )?;
    Ok(())
}

/// Semantic colour names from frontend/src/styles/tokens.css.
pub const APPEARANCE_TOKENS: &[&str] = &[
    "--bg-app",
    "--bg-sidebar",
    "--bg-pane",
    "--bg-raised",
    "--bg-hover",
    "--bg-active",
    "--bg-selected",
    "--bg-sunken",
    "--bg-skeleton",
    "--image-backdrop-a",
    "--image-backdrop-b",
    "--text",
    "--text-strong",
    "--text-muted",
    "--text-faint",
    "--border",
    "--border-strong",
    "--accent",
    "--accent-solid",
    "--accent-soft",
    "--on-accent",
    "--focus-ring",
    "--mention",
    "--mention-bg",
    "--mention-chip-bg",
    "--mention-text",
    "--success",
    "--success-text",
    "--warning",
    "--warning-text",
    "--danger",
    "--danger-solid",
    "--danger-soft",
    "--danger-text",
    "--on-danger",
    "--presence-online",
    "--presence-away",
    "--presence-dnd",
    "--presence-offline",
    "--agent",
    "--agent-text",
    "--agent-soft",
    "--scrim",
    "--tooltip-bg",
    "--tooltip-text",
    "--code-plain",
    "--code-comment",
    "--code-punctuation",
    "--code-keyword",
    "--code-control",
    "--code-string",
    "--code-regexp",
    "--code-special",
    "--code-number",
    "--code-variable",
    "--code-constant",
    "--code-function",
    "--code-type",
    "--code-invalid",
    "--code-inserted",
    "--code-deleted",
];

/// Opaque future versions round-trip; this build validates every v1 key before writing.
pub fn validate_appearance(value: &Value) -> Result<()> {
    validate_appearance_preserving(value, &Map::new())
}

fn appearance_error(message: String) -> crate::Error {
    let mut errors = crate::Errors::default();
    errors.add("appearance_preferences", message);
    crate::Error::RecordInvalid(errors)
}

fn validate_appearance_preserving(value: &Value, preserved: &Map<String, Value>) -> Result<()> {
    let reject = appearance_error;
    if value.to_string().len() > 8192 {
        return Err(reject("must be at most 8192 bytes".into()));
    }
    let object = value
        .as_object()
        .ok_or_else(|| reject("must be a versioned JSON object".into()))?;
    let version = object
        .get("version")
        .and_then(Value::as_u64)
        .filter(|version| *version > 0)
        .ok_or_else(|| reject("version must be a positive integer".into()))?;
    if version != 1 {
        return Ok(());
    }
    for (key, value) in object {
        let options: &[&str] = match key.as_str() {
            "version" => continue,
            "palette" => &["smartfire", "graphite", "ocean", "forest", "ember", "rose"],
            "font" => &["inter", "system", "atkinson", "serif", "mono"],
            "density" => &["comfortable", "compact"],
            "motion" => &["system", "reduce", "full"],
            // The Home welcome card, once its person closes it (the guide reopens it).
            "welcome" => &["dismissed"],
            "enterToSend" | "autoConvertEmoticons" => {
                if !value.is_boolean() {
                    return Err(reject(format!("{key} must be a boolean")));
                }
                continue;
            }
            "tokens" | "lightTokens" | "darkTokens" => {
                let tokens = value
                    .as_object()
                    .ok_or_else(|| reject(format!("{key} must be a colour map")))?;
                for (name, colour) in tokens {
                    if !APPEARANCE_TOKENS.contains(&name.as_str()) {
                        return Err(reject(format!("token {name} is not allowed")));
                    }
                    if !colour.as_str().is_some_and(valid_colour) {
                        return Err(reject(format!("token {name} must be a hex or rgb colour")));
                    }
                }
                continue;
            }
            _ if preserved.get(key) == Some(value) => continue,
            _ => return Err(reject(format!("key {key} is not allowed in version 1"))),
        };
        if !value.as_str().is_some_and(|value| options.contains(&value)) {
            return Err(reject(format!(
                "{key} must be one of {}",
                options.join(", ")
            )));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LegacyTokenScope {
    Light,
    Dark,
    Both,
}

const WHITE_RGB: [u8; 3] = [255, 255, 255];
const DARK_PANE_RGB: [u8; 3] = [29, 31, 36];

const LEGACY_SURFACE_TOKENS: &[&str] = &[
    "--bg-sidebar",
    "--bg-app",
    "--bg-raised",
    "--bg-selected",
    "--bg-sunken",
    "--bg-hover",
    "--bg-active",
];

const LEGACY_TEXT_TOKENS: &[&str] = &["--text", "--text-strong", "--text-muted"];

fn linearize_channel(channel: u8) -> f64 {
    let c = f64::from(channel) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(rgb: [u8; 3]) -> f64 {
    0.2126 * linearize_channel(rgb[0])
        + 0.7152 * linearize_channel(rgb[1])
        + 0.0722 * linearize_channel(rgb[2])
}

fn composite_rgb(fg: [u8; 3], alpha: f64, bg: [u8; 3]) -> [u8; 3] {
    let mix = |front: u8, back: u8| -> u8 {
        (f64::from(front) * alpha + f64::from(back) * (1.0 - alpha))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [mix(fg[0], bg[0]), mix(fg[1], bg[1]), mix(fg[2], bg[2])]
}

fn surface_luminance_signal(rgb: [u8; 3], alpha: f64) -> Option<f64> {
    if alpha == 0.0 {
        return None;
    }
    let on_light = relative_luminance(composite_rgb(rgb, alpha, WHITE_RGB));
    let on_dark = relative_luminance(composite_rgb(rgb, alpha, DARK_PANE_RGB));
    if (on_light >= 0.25 && on_dark >= 0.25) || (on_light < 0.25 && on_dark < 0.25) {
        Some((on_light + on_dark) / 2.0)
    } else {
        None
    }
}

/// Matches frontend `legacyTokenScope` so concurrent migrations off legacy flat `tokens`
/// preserve the untouched theme atomically inside the DB writer transaction.
fn legacy_token_scope(tokens: &Map<String, Value>) -> LegacyTokenScope {
    if let Some((rgb, alpha)) = tokens
        .get("--bg-pane")
        .and_then(Value::as_str)
        .and_then(parse_colour)
        && let Some(signal) = surface_luminance_signal(rgb, alpha)
    {
        return if signal >= 0.25 {
            LegacyTokenScope::Light
        } else {
            LegacyTokenScope::Dark
        };
    }

    let mut surfaces = Vec::new();
    for name in LEGACY_SURFACE_TOKENS {
        if let Some((rgb, alpha)) = tokens
            .get(*name)
            .and_then(Value::as_str)
            .and_then(parse_colour)
            && let Some(signal) = surface_luminance_signal(rgb, alpha)
        {
            surfaces.push(signal);
        }
    }
    if !surfaces.is_empty() {
        let average = surfaces.iter().sum::<f64>() / surfaces.len() as f64;
        return if average >= 0.25 {
            LegacyTokenScope::Light
        } else {
            LegacyTokenScope::Dark
        };
    }

    for name in LEGACY_TEXT_TOKENS {
        let Some((rgb, alpha)) = tokens
            .get(*name)
            .and_then(Value::as_str)
            .and_then(parse_colour)
        else {
            continue;
        };
        if alpha == 0.0 {
            continue;
        }
        let on_light = relative_luminance(composite_rgb(rgb, alpha, WHITE_RGB));
        let on_dark = relative_luminance(composite_rgb(rgb, alpha, DARK_PANE_RGB));
        if on_light < 0.18 && on_dark < 0.18 {
            return LegacyTokenScope::Light;
        }
        if on_light >= 0.35 && on_dark >= 0.35 {
            return LegacyTokenScope::Dark;
        }
    }

    LegacyTokenScope::Both
}

fn parse_colour(colour: &str) -> Option<([u8; 3], f64)> {
    if let Some(hex) = colour.strip_prefix('#') {
        if !matches!(hex.len(), 3 | 4 | 6 | 8) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return None;
        }
        let expanded: String = if hex.len() <= 4 {
            hex.chars().flat_map(|ch| [ch, ch]).collect()
        } else {
            hex.to_owned()
        };
        let byte = |index: usize| u8::from_str_radix(&expanded[index * 2..index * 2 + 2], 16).ok();
        let rgb = [byte(0)?, byte(1)?, byte(2)?];
        let alpha = if expanded.len() == 8 {
            f64::from(byte(3)?) / 255.0
        } else {
            1.0
        };
        return Some((rgb, alpha));
    }
    let colour = colour.to_ascii_lowercase();
    let channels = colour
        .strip_prefix("rgb(")
        .or_else(|| colour.strip_prefix("rgba("))
        .and_then(|value| value.strip_suffix(')'))?;
    let comma = channels.contains(',');
    let parts: Vec<_> = if comma {
        if channels.contains('/') {
            return None;
        }
        channels.split(',').map(str::trim).collect()
    } else {
        let (rgb, alpha) = channels
            .split_once('/')
            .map_or((channels, None), |(rgb, alpha)| (rgb, Some(alpha.trim())));
        let mut parts: Vec<_> = rgb.split_ascii_whitespace().collect();
        if parts.len() != 3 {
            return None;
        }
        if let Some(alpha) = alpha {
            parts.push(alpha);
        }
        parts
    };
    if !(parts.len() == 3 || parts.len() == 4)
        || (colour.starts_with("rgba(") && comma && parts.len() != 4)
        || (!comma && parts.len() == 4 && channels.matches('/').count() != 1)
    {
        return None;
    }
    let mut parsed = [0.0_f64; 4];
    for (index, value) in parts.iter().enumerate() {
        let channel_max = if index < 3 { 255.0 } else { 1.0 };
        let (number, is_percent) = match value.strip_suffix('%') {
            Some(number) => (number, true),
            None => (*value, false),
        };
        let n = number.parse::<f64>().ok()?;
        let limit = if is_percent { 100.0 } else { channel_max };
        if !n.is_finite() || !(0.0..=limit).contains(&n) {
            return None;
        }
        // Match JS `(number * max) / 100` so percentage channels like 50% round identically (127.5 -> 128).
        parsed[index] = if is_percent {
            (n * channel_max) / 100.0
        } else {
            n
        };
    }
    let rgb = [
        parsed[0].round().clamp(0.0, 255.0) as u8,
        parsed[1].round().clamp(0.0, 255.0) as u8,
        parsed[2].round().clamp(0.0, 255.0) as u8,
    ];
    let alpha = if parts.len() == 4 {
        parsed[3].clamp(0.0, 1.0)
    } else {
        1.0
    };
    Some((rgb, alpha))
}

fn valid_colour(colour: &str) -> bool {
    parse_colour(colour).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TestDb, id};
    use serde_json::json;

    #[test]
    fn appearance_partial_updates_keep_other_fields_and_clear_explicit_nulls() {
        let t = TestDb::new();
        let user = id("david");
        for preferences in [
            json!({"version":1,"palette":"ocean"}),
            json!({"version":1,"font":"mono"}),
        ] {
            t.write(move |tx| {
                update(
                    tx,
                    user,
                    Changes {
                        appearance_preferences: Some(preferences),
                        ..Default::default()
                    },
                )
            });
        }
        assert_eq!(
            t.read(move |conn| appearance(conn, user))
                .appearance_preferences,
            Some(json!({"version":1,"palette":"ocean","font":"mono"}))
        );
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({"palette":null})),
                    ..Default::default()
                },
            )
        });
        assert_eq!(
            t.read(move |conn| appearance(conn, user))
                .appearance_preferences,
            Some(json!({"version":1,"font":"mono"}))
        );
    }

    #[test]
    fn appearance_per_theme_tokens_merge_independently_and_migrate_legacy_tokens() {
        let t = TestDb::new();
        let user = id("david");
        for preferences in [
            json!({"version":1,"palette":"ocean","tokens":{"--bg-pane":"#ffffff","--text":"#0d0d12"}}),
            json!({"tokens":null,"lightTokens":{"--bg-pane":"#ffffff","--text":"#0d0d12"}}),
            json!({"darkTokens":{"--bg-pane":"#141820","--text":"#eef1f5"}}),
        ] {
            t.write(move |tx| {
                update(
                    tx,
                    user,
                    Changes {
                        appearance_preferences: Some(preferences),
                        ..Default::default()
                    },
                )
            });
        }
        assert_eq!(
            t.read(move |conn| appearance(conn, user))
                .appearance_preferences,
            Some(json!({
                "version": 1,
                "palette": "ocean",
                "lightTokens": {"--bg-pane": "#ffffff", "--text": "#0d0d12"},
                "darkTokens": {"--bg-pane": "#141820", "--text": "#eef1f5"},
            }))
        );
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({"darkTokens":null})),
                    ..Default::default()
                },
            )
        });
        assert_eq!(
            t.read(move |conn| appearance(conn, user))
                .appearance_preferences,
            Some(json!({
                "version": 1,
                "palette": "ocean",
                "lightTokens": {"--bg-pane": "#ffffff", "--text": "#0d0d12"},
            }))
        );
    }

    #[test]
    fn appearance_concurrent_legacy_migration_preserves_other_theme_in_either_order() {
        let user = id("david");
        let legacy_light = json!({
            "version": 1,
            "palette": "ocean",
            "tokens": {"--bg-pane": "#ffffff", "--text": "#0d0d12"},
        });
        let light_patch = json!({
            "lightTokens": {"--bg-pane": "#ffffff", "--text": "#0d0d12", "--accent-solid": "#4353ff"},
        });
        let dark_patch = json!({
            "darkTokens": {"--bg-pane": "#10141c"},
        });

        for patches in [
            [light_patch.clone(), dark_patch.clone()],
            [dark_patch.clone(), light_patch.clone()],
        ] {
            let t = TestDb::new();
            let initial = legacy_light.clone();
            t.write(move |tx| {
                update(
                    tx,
                    user,
                    Changes {
                        appearance_preferences: Some(initial),
                        ..Default::default()
                    },
                )
            });
            for patch in patches {
                t.write(move |tx| {
                    update(
                        tx,
                        user,
                        Changes {
                            appearance_preferences: Some(patch),
                            ..Default::default()
                        },
                    )
                });
            }
            assert_eq!(
                t.read(move |conn| appearance(conn, user))
                    .appearance_preferences,
                Some(json!({
                    "version": 1,
                    "palette": "ocean",
                    "lightTokens": {"--bg-pane": "#ffffff", "--text": "#0d0d12", "--accent-solid": "#4353ff"},
                    "darkTokens": {"--bg-pane": "#10141c"},
                }))
            );
        }

        // Legacy accent-only tokens apply to both themes: migrating light alone keeps dark's accent.
        let t = TestDb::new();
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({
                        "version": 1,
                        "tokens": {"--accent-solid": "#c2410c"},
                    })),
                    ..Default::default()
                },
            )
        });
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(
                        json!({"lightTokens": {"--accent-solid": "#4353ff"}}),
                    ),
                    ..Default::default()
                },
            )
        });
        assert_eq!(
            t.read(move |conn| appearance(conn, user))
                .appearance_preferences,
            Some(json!({
                "version": 1,
                "lightTokens": {"--accent-solid": "#4353ff"},
                "darkTokens": {"--accent-solid": "#c2410c"},
            }))
        );

        // Transparent legacy pane with dark ink scopes to light, so a dark-only save preserves it under lightTokens.
        let t = TestDb::new();
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({
                        "version": 1,
                        "tokens": {"--bg-pane": "#0000", "--text": "#111111"},
                    })),
                    ..Default::default()
                },
            )
        });
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({"darkTokens": {"--bg-pane": "#10141c"}})),
                    ..Default::default()
                },
            )
        });
        assert_eq!(
            t.read(move |conn| appearance(conn, user))
                .appearance_preferences,
            Some(json!({
                "version": 1,
                "lightTokens": {"--bg-pane": "#0000", "--text": "#111111"},
                "darkTokens": {"--bg-pane": "#10141c"},
            }))
        );

        // Resetting light on a legacy light palette clears legacy tokens completely.
        let t = TestDb::new();
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({
                        "version": 1,
                        "tokens": {"--bg-pane": "#ffffff", "--text": "#0d0d12"},
                    })),
                    ..Default::default()
                },
            )
        });
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({"lightTokens": null})),
                    ..Default::default()
                },
            )
        });
        assert_eq!(
            t.read(move |conn| appearance(conn, user))
                .appearance_preferences,
            Some(json!({"version": 1}))
        );

        // Percentage rounding parity with JS: rgb(70% 50% 0%) rounds green to 128 (Light),
        // so a first dark-only save preserves it under lightTokens instead of dropping it.
        assert_eq!(parse_colour("rgb(70% 50% 0%)"), Some(([179, 128, 0], 1.0)));
        let t = TestDb::new();
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({
                        "version": 1,
                        "tokens": {"--bg-pane": "rgb(70% 50% 0%)"},
                    })),
                    ..Default::default()
                },
            )
        });
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({"darkTokens": {"--bg-pane": "#10141c"}})),
                    ..Default::default()
                },
            )
        });
        assert_eq!(
            t.read(move |conn| appearance(conn, user))
                .appearance_preferences,
            Some(json!({
                "version": 1,
                "lightTokens": {"--bg-pane": "rgb(70% 50% 0%)"},
                "darkTokens": {"--bg-pane": "#10141c"},
            }))
        );

        // Scientific-notation CSS numbers (accepted on origin/main) stay valid on subsequent
        // non-token saves and migrate with the same polarity as JS.
        assert_eq!(parse_colour("rgb(1e2 0 0)"), Some(([100, 0, 0], 1.0)));
        assert_eq!(
            parse_colour("rgb(255\n255 255)"),
            Some(([255, 255, 255], 1.0))
        );
        let t = TestDb::new();
        t.write(move |tx| {
            tx.conn().execute(
                "UPDATE users SET appearance_preferences=? WHERE id=?",
                rusqlite::params![
                    json!({
                        "version": 1,
                        "tokens": {"--bg-pane": "rgb(1e2 0 0)"},
                    })
                    .to_string(),
                    user
                ],
            )?;
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({"font": "mono"})),
                    ..Default::default()
                },
            )
        });
        assert_eq!(
            t.read(move |conn| appearance(conn, user))
                .appearance_preferences,
            Some(json!({
                "version": 1,
                "font": "mono",
                "tokens": {"--bg-pane": "rgb(1e2 0 0)"},
            }))
        );
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({"lightTokens": {"--bg-pane": "#ffffff"}})),
                    ..Default::default()
                },
            )
        });
        assert_eq!(
            t.read(move |conn| appearance(conn, user))
                .appearance_preferences,
            Some(json!({
                "version": 1,
                "font": "mono",
                "lightTokens": {"--bg-pane": "#ffffff"},
                "darkTokens": {"--bg-pane": "rgb(1e2 0 0)"},
            }))
        );

        // Multiline CSS whitespace in rgb() migrates to lightTokens identically to JS.
        let t = TestDb::new();
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({
                        "version": 1,
                        "tokens": {"--bg-pane": "rgb(255\n255 255)"},
                    })),
                    ..Default::default()
                },
            )
        });
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(json!({"darkTokens": {"--bg-pane": "#10141c"}})),
                    ..Default::default()
                },
            )
        });
        assert_eq!(
            t.read(move |conn| appearance(conn, user))
                .appearance_preferences,
            Some(json!({
                "version": 1,
                "lightTokens": {"--bg-pane": "rgb(255\n255 255)"},
                "darkTokens": {"--bg-pane": "#10141c"},
            }))
        );
    }

    #[test]
    fn appearance_partial_updates_preserve_unknown_and_future_fields() {
        let t = TestDb::new();
        let user = id("david");
        for version in [1, 42] {
            t.write(move |tx| {
                tx.conn().execute(
                    "UPDATE users SET appearance_preferences=? WHERE id=?",
                    rusqlite::params![
                        json!({"version":version,"future":{"keep":[1,2,3]},"palette":"ocean"})
                            .to_string(),
                        user
                    ],
                )?;
                update(
                    tx,
                    user,
                    Changes {
                        appearance_preferences: Some(json!({"font":"mono"})),
                        ..Default::default()
                    },
                )
            });
            assert_eq!(
                t.read(move |conn| appearance(conn, user))
                    .appearance_preferences,
                Some(
                    json!({"version":version,"future":{"keep":[1,2,3]},"palette":"ocean","font":"mono"})
                )
            );
        }
    }

    #[test]
    fn appearance_partial_updates_validate_the_merged_size_and_roll_back() {
        let t = TestDb::new();
        let user = id("david");
        let before = json!({"version":42,"future":"x".repeat(8150)});
        let stored = before.clone();
        t.write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    appearance_preferences: Some(stored),
                    ..Default::default()
                },
            )
        });
        let result = t.try_write(move |tx| {
            update(
                tx,
                user,
                Changes {
                    theme: Some("dark".into()),
                    appearance_preferences: Some(json!({"another":"y".repeat(100)})),
                    ..Default::default()
                },
            )
        });
        let Err(crate::Error::RecordInvalid(errors)) = result else {
            panic!("merged size must be rejected")
        };
        assert!(format!("{errors:?}").contains("8192"));
        let after = t.read(move |conn| appearance(conn, user));
        assert_eq!(after.appearance_preferences, Some(before));
        assert_eq!(after.theme, "system");
    }

    #[test]
    fn appearance_round_trips_v1_and_opaque_versions_without_changing_legacy_columns() {
        let user = id("david");
        for preferences in [
            json!({"version":1,"palette":"rose","font":"mono","density":"compact","motion":"reduce","enterToSend":false,"autoConvertEmoticons":false,"tokens":{"--accent":"#abcd","--text":"rgba(10, 20, 30, 0.5)"}}),
            json!({"version":42,"future":{"nested":[true,null,"keep"]}}),
        ] {
            let t = TestDb::new();
            assert!(
                t.read(move |conn| appearance(conn, user))
                    .appearance_preferences
                    .is_none()
            );
            let before = t.read(move |conn| appearance(conn, user));
            let expected = preferences.clone();
            t.write(move |tx| {
                update(
                    tx,
                    user,
                    Changes {
                        appearance_preferences: Some(preferences),
                        ..Default::default()
                    },
                )
            });
            let after = t.read(move |conn| appearance(conn, user));
            assert_eq!(after.appearance_preferences, Some(expected));
            assert_eq!(
                (after.theme, after.text_size),
                (before.theme.clone(), before.text_size.clone())
            );
            t.write(move |tx| update(tx, user, Changes::default()));
            assert_eq!(
                t.read(move |conn| appearance(conn, user))
                    .appearance_preferences,
                after.appearance_preferences
            );
        }
    }

    #[test]
    fn appearance_validation_rejects_bad_keys_presets_colours_versions_and_size() {
        for value in [
            json!([]),
            json!({}),
            json!({"version":-1}),
            json!({"version":1.5}),
            json!({"version":1,"palette":"neon"}),
            json!({"version":1,"font":"comic"}),
            json!({"version":1,"density":"small"}),
            json!({"version":1,"motion":"off"}),
            json!({"version":1,"enterToSend":"false"}),
            json!({"version":1,"enterToSend":1}),
            json!({"version":1,"autoConvertEmoticons":"true"}),
            json!({"version":1,"autoConvertEmoticons":[]}),
            json!({"version":1,"tokens":{"--space-1":"#123456"}}),
            json!({"version":1,"lightTokens":"not-a-map"}),
            json!({"version":1,"lightTokens":{"--space-1":"#123456"}}),
            json!({"version":1,"lightTokens":{"--accent":"red"}}),
            json!({"version":1,"darkTokens":[]}),
            json!({"version":1,"darkTokens":{"--accent":"rgb(256, 0, 0)"}}),
            json!({"version":1,"tokens":{"--accent":"red"}}),
            json!({"version":1,"tokens":{"--accent":"rgb(1 / 2 3)"}}),
            json!({"version":1,"tokens":{"--accent":"rgb(1 2 3 /)"}}),
            json!({"version":1,"tokens":{"--accent":"rgb(256, 0, 0)"}}),
            json!({"version":1,"tokens":{"--accent":"rgba(0, 0, 0, 2)"}}),
            json!({"version":2,"future":"x".repeat(8193)}),
        ] {
            assert!(
                matches!(
                    validate_appearance(&value),
                    Err(crate::Error::RecordInvalid(_))
                ),
                "{value}"
            );
        }
        for colour in [
            "#abc",
            "#abcd",
            "#123ABC",
            "#123ABCff",
            "rgb(0, 255, 10)",
            "rgb(10% 20% 30% / 50%)",
            "rgba(10, 20, 30, .5)",
        ] {
            validate_appearance(&json!({"version":1,"tokens":{"--accent":colour}})).unwrap();
            validate_appearance(&json!({"version":1,"lightTokens":{"--accent":colour},"darkTokens":{"--bg-pane":colour}})).unwrap();
        }
        let css = include_str!("../../../../../frontend/src/styles/tokens.css");
        let colours = css
            .split("Semantic colour")
            .nth(1)
            .unwrap()
            .split("/* Shadows:")
            .next()
            .unwrap();
        let declarations: Vec<_> = colours
            .lines()
            .filter_map(|line| line.trim().split_once(':').map(|(name, _)| name))
            .filter(|name| name.starts_with("--"))
            .collect();
        assert_eq!(APPEARANCE_TOKENS, declarations);
    }

    #[test]
    fn appearance_migration_adds_only_a_nullable_column_on_the_previous_schema() {
        let catalog = crate::migrations::catalog();
        let appearance = catalog
            .iter()
            .position(|migration| migration.version == "20261010150000")
            .unwrap();
        let previous = crate::schema::generate(&catalog[..appearance]).unwrap();
        let manifest: Vec<&str> = crate::schema::baseline_versions()
            .map(|version| -> &str { version })
            .chain(
                catalog[..=appearance]
                    .iter()
                    .map(|migration| migration.version.as_str()),
            )
            .collect();
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(&previous.schema_sql).unwrap();
        for version in previous.schema_migrations.lines() {
            conn.execute("INSERT INTO schema_migrations VALUES (?)", [version])
                .unwrap();
        }
        conn.execute("INSERT INTO users(id,name,theme,text_size,created_at,updated_at) VALUES(1,'Ada','dark','large','2026-10-10','2026-10-10')", []).unwrap();
        assert_eq!(
            crate::migrations::migrate_with(&mut conn, &manifest, &catalog[..=appearance]).unwrap(),
            ["20261010150000"]
        );
        let row: (String, String, Option<String>) = conn
            .query_row(
                "SELECT theme,text_size,appearance_preferences FROM users WHERE id=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, ("dark".into(), "large".into(), None));
        assert!(
            crate::migrations::migrate_with(&mut conn, &manifest, &catalog[..=appearance])
                .unwrap()
                .is_empty()
        );
        crate::migrations::migrate(&mut conn).unwrap();
        let row: (String, String, Option<String>) = conn
            .query_row(
                "SELECT theme,text_size,appearance_preferences FROM users WHERE id=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, ("dark".into(), "large".into(), None));
    }
}
