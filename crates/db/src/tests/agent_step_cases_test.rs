//! Every AgentStepTest case exercises the model, its validators and parent deletion.
use super::*;
use crate::{AgentStep, Message, NewAgentStep, NewMessage};
use serde_json::{Value, json};
fn setup() -> (TestDb, i64) {
    let t = super::channel_thread_test::frozen();
    let m = t.write(|tx| {
        tx.conn().execute("DELETE FROM agent_steps", [])?;
        Ok(Message::create(
            tx,
            NewMessage {
                room_id: id("watercooler"),
                creator_id: id("bender"),
                markdown_source: Some("Working on it".into()),
                ..Default::default()
            },
        )?
        .id)
    });
    (t, m)
}
fn base(mid: i64) -> NewAgentStep {
    NewAgentStep {
        agent_id: id("bender_agent"),
        message_id: mid,
        name: "Run tests".into(),
        ..Default::default()
    }
}
fn errors(e: crate::Errors) -> Value {
    let mut v = serde_json::Map::new();
    for (field, message) in e.0 {
        v.entry(field.to_owned())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .unwrap()
            .push(json!(message));
    }
    Value::Object(v)
}
fn oracle(key: &str) -> Value {
    let v: Value = serde_json::from_str(include_str!(
        "../../../../vectors/agents_step_contract.json"
    ))
    .unwrap();
    v["validation"][key].clone()
}
#[test]
fn ws11_step_case_attaches_to_own_message() {
    let (t, m) = setup();
    t.write(move |tx| {
        let step = AgentStep::create(
            tx,
            NewAgentStep {
                status: "running".into(),
                input_summary: Some("bundle exec rails test".into()),
                duration_ms: Some(1200),
                ..base(m)
            },
        )?;
        assert_eq!(step.message_id, m);
        assert_eq!(step.position, 0);
        assert_eq!(step.status, "running");
        Ok(())
    });
}
#[test]
fn ws11_step_case_rejects_foreign_message() {
    let (t, _) = setup();
    t.write(|tx| {
        let m = Message::create(
            tx,
            NewMessage {
                room_id: id("watercooler"),
                creator_id: id("david"),
                markdown_source: Some("Mine".into()),
                ..Default::default()
            },
        )?;
        let a = base(m.id);
        assert_eq!(
            errors(AgentStep::validate(tx.conn(), &a, None)?),
            oracle("foreign")
        );
        assert!(matches!(
            AgentStep::create(tx, a),
            Err(crate::Error::RecordInvalid(_))
        ));
        Ok(())
    });
}
#[test]
fn ws11_step_case_count_capped_per_parent() {
    let (t, m) = setup();
    t.write(move |tx| {
        for n in 0..50 {
            AgentStep::create(
                tx,
                NewAgentStep {
                    name: format!("Step {n}"),
                    ..base(m)
                },
            )?;
        }
        let a = base(m);
        assert_eq!(
            errors(AgentStep::validate(tx.conn(), &a, None)?),
            oracle("limit")
        );
        assert!(matches!(
            AgentStep::create(tx, a),
            Err(crate::Error::RecordInvalid(_))
        ));
        Ok(())
    });
}
#[test]
fn ws11_step_case_field_sizes_capped() {
    let (t, m) = setup();
    t.write(move |tx| {
        let a = NewAgentStep {
            name: "x".repeat(121),
            input_summary: Some("x".repeat(1001)),
            output_summary: Some("x".repeat(1001)),
            status: "exploding".into(),
            duration_ms: Some(-1),
            ..base(m)
        };
        assert_eq!(
            errors(AgentStep::validate(tx.conn(), &a, None)?),
            oracle("oversized")
        );
        assert!(matches!(
            AgentStep::create(tx, a),
            Err(crate::Error::RecordInvalid(_))
        ));
        Ok(())
    });
}
#[test]
fn ws11_step_case_positions_follow_creation() {
    let (t, m) = setup();
    t.write(move |tx| {
        let a = AgentStep::create(
            tx,
            NewAgentStep {
                name: "First".into(),
                ..base(m)
            },
        )?;
        let b = AgentStep::create(
            tx,
            NewAgentStep {
                name: "Second".into(),
                ..base(m)
            },
        )?;
        let mut q = tx
            .conn()
            .prepare("SELECT id FROM agent_steps WHERE message_id=? ORDER BY position,id")?;
        let actual = q
            .query_map([m], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assert_eq!(actual, vec![a.id, b.id]);
        assert_eq!([a.position, b.position], [0, 1]);
        Ok(())
    });
}
#[test]
fn ws11_step_case_parent_deletion_cascades() {
    let (t, m) = setup();
    t.write(move |tx| {
        let a = AgentStep::create(tx, base(m))?;
        Message::find(tx.conn(), m)?.destroy(tx)?;
        assert!(AgentStep::find(tx.conn(), a.id)?.is_none());
        Ok(())
    });
}
