//! Wire shapes of the S4 contract B types: the agent event ledger.

use serde_json::json;

use crate::tests::{assert_wire, user};
use crate::*;

fn ledger_event() -> AgentLedgerEvent {
    AgentLedgerEvent {
        id: 501,
        event_type: AgentLedgerEventType::GithubActionCompleted,
        outcome: Some(AgentDeliveryOutcome::Delivered),
        created_at: "2026-10-06T09:30:00.000Z".into(),
        room_id: Some(12),
        room_name: Some("general".into()),
        actor_id: Some(7),
        message_id: Some(9001),
        hop: 1,
        detail: None,
        webhook_status: AgentWebhookStatus::Failed,
        webhook_attempts: 2,
        webhook_last_error: Some("HTTP 500".into()),
        external: Some(AgentExternalResult {
            action: Some("merge_pull_request".into()),
            status: Some("succeeded".into()),
            message: None,
        }),
        content: Some("Merging #42 now".into()),
    }
}

fn ledger_event_wire() -> serde_json::Value {
    json!({
        "id": 501,
        "eventType": "github_action_completed",
        "outcome": "delivered",
        "createdAt": "2026-10-06T09:30:00.000Z",
        "roomId": 12,
        "roomName": "general",
        "actorId": 7,
        "messageId": 9001,
        "hop": 1,
        "detail": null,
        "webhookStatus": "failed",
        "webhookAttempts": 2,
        "webhookLastError": "HTTP 500",
        "external": {"action": "merge_pull_request", "status": "succeeded", "message": null},
        "content": "Merging #42 now",
    })
}

#[test]
fn ledger_page_round_trips() {
    assert_wire(
        &AgentLedgerPage {
            events: vec![ledger_event()],
            users: vec![user()],
            next_cursor: Some("NTAx".into()),
        },
        json!({
            "events": [ledger_event_wire()],
            "users": [serde_json::to_value(user()).unwrap()],
            "nextCursor": "NTAx",
        }),
    );
}

#[test]
fn ledger_entry_without_a_delivery_has_nulls() {
    let posted = AgentLedgerEvent {
        id: 502,
        event_type: AgentLedgerEventType::Posted,
        outcome: None,
        room_id: None,
        room_name: None,
        actor_id: None,
        message_id: None,
        hop: 0,
        webhook_status: AgentWebhookStatus::None,
        webhook_attempts: 0,
        webhook_last_error: None,
        external: None,
        content: None,
        ..ledger_event()
    };
    let wire = serde_json::to_value(&posted).unwrap();
    assert_eq!(wire["eventType"], "posted");
    assert_eq!(wire["outcome"], json!(null));
    assert_eq!(wire["webhookStatus"], "none");
    assert_eq!(wire["external"], json!(null));
    assert_wire(&posted, wire);
}

#[test]
fn ledger_enums_are_the_classic_strings() {
    let types = [
        (AgentLedgerEventType::Mention, "mention"),
        (AgentLedgerEventType::DirectMessage, "direct_message"),
        (AgentLedgerEventType::Reply, "reply"),
        (AgentLedgerEventType::ApprovalDecided, "approval_decided"),
        (
            AgentLedgerEventType::GithubActionCompleted,
            "github_action_completed",
        ),
        (
            AgentLedgerEventType::FizzyActionCompleted,
            "fizzy_action_completed",
        ),
        (AgentLedgerEventType::SlashCommand, "slash_command"),
        (AgentLedgerEventType::Posted, "posted"),
        (
            AgentLedgerEventType::DeliverySuppressedRateLimit,
            "delivery_suppressed_rate_limit",
        ),
        (
            AgentLedgerEventType::DeliverySuppressedHopLimit,
            "delivery_suppressed_hop_limit",
        ),
        (
            AgentLedgerEventType::DeliverySuppressedRevoked,
            "delivery_suppressed_revoked",
        ),
    ];
    for (value, wire) in types {
        assert_wire(&value, json!(wire));
    }
    for (value, wire) in [
        (AgentWebhookStatus::None, "none"),
        (AgentWebhookStatus::Pending, "pending"),
        (AgentWebhookStatus::Delivered, "delivered"),
        (AgentWebhookStatus::Failed, "failed"),
    ] {
        assert_wire(&value, json!(wire));
    }
    for (value, wire) in [
        (AgentDeliveryOutcome::Pending, "pending"),
        (AgentDeliveryOutcome::Delivered, "delivered"),
        (AgentDeliveryOutcome::Acknowledged, "acknowledged"),
        (AgentDeliveryOutcome::Suppressed, "suppressed"),
    ] {
        assert_wire(&value, json!(wire));
    }
}
