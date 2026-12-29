use campfire_api_types::{AgentRuntime, AgentRuntimeMetadata};
use campfire_db::Agent;
use serde_json::Value;

pub fn read(agent: &Agent) -> Option<AgentRuntime> {
    agent
        .runtime_json
        .as_deref()
        .and_then(|v| serde_json::from_str::<AgentRuntimeMetadata>(v).ok())
        .map(AgentRuntime::Metadata)
        .or_else(|| {
            agent
                .runtime
                .clone()
                .filter(|s| !s.trim().is_empty())
                .map(AgentRuntime::Label)
        })
}

pub fn validate(value: Value) -> Result<Option<String>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    if !value.is_object()
        || value
            .as_object()
            .is_some_and(|map| map.values().any(Value::is_null))
    {
        return Err("Expected runtime metadata");
    }
    let mut metadata: AgentRuntimeMetadata =
        serde_json::from_value(value).map_err(|_| "Invalid runtime metadata")?;
    for list in [&mut metadata.models, &mut metadata.tools]
        .into_iter()
        .flatten()
    {
        if list.len() > 32 {
            return Err("Use at most 32 models or tools");
        }
        for item in list {
            clean(item, false)?;
        }
    }
    for item in [
        &mut metadata.harness,
        &mut metadata.model,
        &mut metadata.host,
        &mut metadata.version,
    ]
    .into_iter()
    .flatten()
    {
        clean(item, false)?;
    }
    if let Some(notes) = &mut metadata.notes {
        clean(notes, true)?;
    }
    let encoded = serde_json::to_string(&metadata).expect("runtime metadata encodes");
    if encoded.len() > 4096 {
        return Err("Runtime metadata exceeds 4 KiB");
    }
    Ok(Some(encoded))
}

fn clean(text: &mut String, notes: bool) -> Result<(), &'static str> {
    if text.trim().is_empty()
        || text
            .chars()
            .any(|c| c.is_control() && !(notes && c == '\n'))
    {
        return Err("Expected printable runtime text");
    }
    *text = text.trim().to_owned();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn runtime_metadata_is_bounded_and_printable() {
        let at_limit = json!({"notes":"a".repeat(4084)});
        assert_eq!(validate(at_limit).unwrap().unwrap().len(), 4096);
        assert!(validate(json!({"models":vec!["model";32]})).is_ok());
        for invalid in [
            json!({"tools":vec!["tool";33]}),
            json!({"notes":"a".repeat(4085)}),
            json!({"tools":[" "]}),
            json!({"model":"a\nb"}),
            json!({"notes":"a\tb"}),
            json!({"host":null}),
            json!({"unknown":true}),
            json!("label"),
        ] {
            assert!(validate(invalid.clone()).is_err(), "{invalid}");
        }
        assert_eq!(validate(Value::Null).unwrap(), None);
        let cleaned =
            validate(json!({"model":" main ","notes":" first\nsecond ","tools":[" git "]}))
                .unwrap()
                .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&cleaned).unwrap(),
            json!({"model":"main","notes":"first\nsecond","tools":["git"]})
        );
    }
}
