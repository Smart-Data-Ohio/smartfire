//! Public-client registration metadata accepted by the MCP authorization server.
use super::client::{loopback, redirect_url};
use serde_json::{Value, json};

pub struct Registration {
    pub client_name: String,
    pub client_uri: Option<String>,
    pub redirect_uris: Vec<String>,
    pub metadata: Value,
}

impl Registration {
    pub fn parse(value: Value) -> Result<Self, &'static str> {
        let invalid = "invalid_client_metadata";
        let client_name = value["client_name"].as_str().ok_or(invalid)?;
        if client_name.trim().is_empty()
            || client_name.chars().count() > 100
            || value.get("client_secret").is_some()
            || value.get("client_secret_expires_at").is_some()
        {
            return Err(invalid);
        }
        // Registration only issues public clients, so an omitted method means `none` here
        // rather than RFC 7591's `client_secret_basic`. A named method must be `none`.
        if value
            .get("token_endpoint_auth_method")
            .is_some_and(|method| method.as_str() != Some("none"))
        {
            return Err(invalid);
        }
        let redirect_uris: Vec<String> = serde_json::from_value(value["redirect_uris"].clone())
            .map_err(|_| "invalid_redirect_uri")?;
        if redirect_uris.is_empty() || redirect_uris.iter().any(|uri| redirect_url(uri).is_none()) {
            return Err("invalid_redirect_uri");
        }
        if let Some(grants) = value.get("grant_types") {
            let grants: Vec<String> = serde_json::from_value(grants.clone()).map_err(|_| invalid)?;
            if !supported_grants(&grants) {
                return Err(invalid);
            }
        }
        if let Some(responses) = value.get("response_types") {
            let responses: Vec<String> =
                serde_json::from_value(responses.clone()).map_err(|_| invalid)?;
            if responses != ["code"] {
                return Err(invalid);
            }
        }
        match optional(&value, "scope") {
            Some(Value::String(scope)) if scope.split_whitespace().all(|scope| scope == "agent") => {}
            None => {}
            Some(_) => return Err(invalid),
        }
        let client_uri = match optional(&value, "client_uri") {
            None => None,
            Some(Value::String(uri)) if uri.trim().is_empty() => None,
            Some(Value::String(uri)) => {
                let url = redirect_url(uri).ok_or(invalid)?;
                if url.scheme() != "https" && !loopback(&url) {
                    return Err(invalid);
                }
                Some(uri.clone())
            }
            Some(_) => return Err(invalid),
        };
        // Every connection may refresh, so the stored metadata always names both grants.
        let grant_types = ["authorization_code", "refresh_token"];
        // Unknown metadata is ignored, and only the server's accepted values are stored/returned.
        let mut metadata = json!({
            "client_name": client_name,
            "redirect_uris": redirect_uris,
            "token_endpoint_auth_method": "none",
            "grant_types": grant_types,
            "response_types": ["code"],
            "scope": "agent",
        });
        if let Some(uri) = &client_uri {
            metadata["client_uri"] = json!(uri);
        }
        Ok(Self {
            client_name: client_name.to_string(),
            client_uri,
            redirect_uris,
            metadata,
        })
    }
}

/// `authorization_code`, alone or with `refresh_token`, each named once.
fn supported_grants(grants: &[String]) -> bool {
    let code = grants.iter().filter(|g| *g == "authorization_code").count();
    let refresh = grants.iter().filter(|g| *g == "refresh_token").count();
    code == 1 && refresh <= 1 && code + refresh == grants.len()
}

/// A field that is absent or JSON `null`, which client libraries send for unset options.
fn optional<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|value| !value.is_null())
}
