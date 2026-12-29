//! Wire shapes of the S7 admin types.

use serde_json::json;

use crate::tests::assert_wire;
use crate::*;

fn person() -> Person {
    Person {
        id: 8,
        name: "Grace Hopper".into(),
        avatar_url: "/users/8/avatar?v=1700000000".into(),
        role: PersonRole::Administrator,
        banned: false,
        you: false,
        two_factor_enabled: true,
        email_address: Some("grace@example.com".into()),
        google_identity_email: None,
        offer_google_email_link: true,
    }
}

fn person_json() -> serde_json::Value {
    json!({
        "id": 8,
        "name": "Grace Hopper",
        "avatarUrl": "/users/8/avatar?v=1700000000",
        "role": "administrator",
        "banned": false,
        "you": false,
        "twoFactorEnabled": true,
        "emailAddress": "grace@example.com",
        "googleIdentityEmail": null,
        "offerGoogleEmailLink": true
    })
}

#[test]
fn the_workspace_and_its_writes() {
    assert_wire(
        &Workspace {
            afk_policy: crate::AfkPolicy {
                room_id: None,
                timeout_minutes: 5,
            },
            name: "Smart Data".into(),
            logo_url: "/account/logo?v=1700000000".into(),
            logo_still_url: None,
            banner_url: None,
            invite_splash_url: None,
            banner_still_url: None,
            logo_attached: false,
            join_url: "https://chat.example/join/abc-123".into(),
            can_administer: true,
            restrict_room_creation_to_administrators: false,
            upload_limit_bytes: 104_857_600,
            stage_audience_budget: 300,
            member_agents_enabled: true,
            member_agent_limit: 3,
            agent_ping_trust_default: PingTrustDefault::Everyone,
            version: "2.0.0".into(),
            description: "Our community".into(),
            agent_guidelines: "Reply in thread.".into(),
            vanity_slug: Some("smart-data".into()),
            vanity_url: Some("https://chat.example/join/smart-data".into()),
            default_summary_agent_id: None,
            storage_max_file_bytes: 10_485_760,
            storage_quota_bytes: 104_857_600,
        },
        json!({
            "afkPolicy": {"roomId": null, "timeoutMinutes": 5},
            "name": "Smart Data",
            "logoUrl": "/account/logo?v=1700000000",
            "logoStillUrl": null,
            "bannerUrl": null,
            "inviteSplashUrl": null, "bannerStillUrl": null,
            "logoAttached": false,
            "joinUrl": "https://chat.example/join/abc-123",
            "canAdminister": true,
            "restrictRoomCreationToAdministrators": false,
            "uploadLimitBytes": 104857600,
            "stageAudienceBudget": 300,
            "memberAgentsEnabled": true,
            "memberAgentLimit": 3,
            "agentPingTrustDefault": "everyone",
            "version": "2.0.0",
            "description": "Our community",
            "agentGuidelines": "Reply in thread.",
            "vanitySlug": "smart-data",
            "vanityUrl": "https://chat.example/join/smart-data",
            "defaultSummaryAgentId": null,
            "storageMaxFileBytes": 10485760,
            "storageQuotaBytes": 104857600
        }),
    );
    assert_wire(
        &UpdateInviteSplash {
            signed_id: "blob-3".into(),
        },
        json!({"signedId":"blob-3"}),
    );
    assert_wire(
        &UpdateWorkspace {
            afk_policy: None,
            name: None,
            restrict_room_creation_to_administrators: Some(true),
            upload_limit_bytes: None,
            stage_audience_budget: None,
            member_agents_enabled: None,
            member_agent_limit: None,
            agent_ping_trust_default: None,
            description: None,
            agent_guidelines: None,
            vanity_slug: None,
            default_summary_agent_id: None,
            storage_max_file_bytes: None,
            storage_quota_bytes: Some(0),
        },
        json!({ "afkPolicy": null, "name": null, "restrictRoomCreationToAdministrators": true, "uploadLimitBytes": null, "stageAudienceBudget": null, "memberAgentsEnabled": null, "memberAgentLimit": null, "agentPingTrustDefault": null, "description": null, "agentGuidelines": null, "vanitySlug": null, "storageMaxFileBytes": null, "storageQuotaBytes": 0 }),
    );
    assert_wire(
        &UpdateLogo {
            signed_id: "blob-1".into(),
        },
        json!({ "signedId": "blob-1" }),
    );
    assert_wire(
        &UpdateBanner {
            signed_id: "blob-2".into(),
        },
        json!({ "signedId": "blob-2" }),
    );
}

#[test]
fn workspace_branding_sync_wire_shape() {
    let branding = WorkspaceBranding {
        name: "Smart Data".into(),
        logo_url: Some("/account/logo?v=1&animated=1".into()),
        logo_still_url: Some("/account/logo?v=1&still=1".into()),
        banner_url: Some("/account/banner?v=2".into()),
        banner_still_url: Some("/account/banner?v=2&still=1".into()),
    };
    assert_wire(
        &SyncPayload::WorkspaceUpdated(branding),
        json!({"type": "workspace.updated", "data": {
            "name": "Smart Data", "logoUrl": "/account/logo?v=1&animated=1", "logoStillUrl": "/account/logo?v=1&still=1",
            "bannerUrl": "/account/banner?v=2", "bannerStillUrl": "/account/banner?v=2&still=1"
        }}),
    );
}

#[test]
fn workspace_styles_sync_wire_shape() {
    for css in [None, Some(":root { --accent: red; }".into())] {
        assert_wire(
            &SyncPayload::WorkspaceStylesUpdated(CustomStyles { css: css.clone() }),
            json!({"type": "workspace.styles.updated", "data": {"css": css}}),
        );
    }
}

#[test]
fn people_and_the_changes_to_them() {
    assert_wire(
        &PeoplePage {
            people: vec![person()],
            next_page: Some("2".into()),
        },
        json!({ "people": [person_json()], "nextPage": "2" }),
    );
    assert_wire(
        &UpdatePerson {
            role: PersonRole::Member,
        },
        json!({ "role": "member" }),
    );
    assert_wire(
        &PersonChange {
            person: person(),
            notice: Some(
                "Two-step sign-in reset for Grace Hopper. They will set it up again at next sign-in."
                    .into(),
            ),
        },
        json!({
            "person": person_json(),
            "notice": "Two-step sign-in reset for Grace Hopper. They will set it up again at next sign-in."
        }),
    );
    assert_wire(&PersonRemoved { id: 8 }, json!({ "id": 8 }));
}

#[test]
fn custom_styles_and_icons() {
    assert_wire(&CustomStyles { css: None }, json!({ "css": null }));
    assert_wire(
        &WorkspaceIconList {
            icons: vec![WorkspaceIcon {
                id: 3,
                name: "acme".into(),
                title: "Acme Corp".into(),
                creator_name: "Ada Lovelace".into(),
                image_url: "/icons/acme".into(),
                animated: true,
                still_url: "/icons/acme?still=1".into(),
            }],
            animated_limit: 250,
            animated_usage: 1,
        },
        json!({
            "icons": [{
                "id": 3,
                "name": "acme",
                "title": "Acme Corp",
                "creatorName": "Ada Lovelace",
                "imageUrl": "/icons/acme",
                "animated": true,
                "stillUrl": "/icons/acme?still=1"
            }],
            "animatedLimit": 250,
            "animatedUsage": 1
        }),
    );
    assert_wire(
        &CreateIcon {
            name: "acme".into(),
            title: "Acme Corp".into(),
            signed_id: None,
        },
        json!({ "name": "acme", "title": "Acme Corp", "signedId": null }),
    );
}

#[test]
fn an_audit_log_page() {
    assert_wire(
        &AuditLogPage {
            filters: AuditLogFilters {
                actor: Some("ada".into()),
                action: None,
                target_type: Some("User".into()),
                from: Some("2026-10-01".into()),
                to: None,
            },
            entries: vec![AuditLogEntry {
                id: 41,
                created_at: "2026-10-06T10:00:00.000Z".into(),
                action: "user.role_change".into(),
                actor: Some("Ada Lovelace".into()),
                target: Some("Grace Hopper".into()),
                target_type: Some("User".into()),
                changes: "role: member → administrator".into(),
                ip_address: None,
            }],
            next_page: None,
            actions: vec!["user.role_change".into()],
            target_types: vec!["User".into()],
            export_url: "/account/audit_log.csv?actor=ada".into(),
            export_truncated: false,
            export_limit: 5000,
            time_zone: "America/New_York".into(),
        },
        json!({
            "filters": {
                "actor": "ada",
                "action": null,
                "targetType": "User",
                "from": "2026-10-01",
                "to": null
            },
            "entries": [{
                "id": 41,
                "createdAt": "2026-10-06T10:00:00.000Z",
                "action": "user.role_change",
                "actor": "Ada Lovelace",
                "target": "Grace Hopper",
                "targetType": "User",
                "changes": "role: member → administrator",
                "ipAddress": null
            }],
            "nextPage": null,
            "actions": ["user.role_change"],
            "targetTypes": ["User"],
            "exportUrl": "/account/audit_log.csv?actor=ada",
            "exportTruncated": false,
            "exportLimit": 5000,
            "timeZone": "America/New_York"
        }),
    );
}

#[test]
fn integrations_health() {
    let issue = || HealthIssue {
        subject: "ada".into(),
        detail: "token revoked".into(),
    };
    let issue_json = json!({ "subject": "ada", "detail": "token revoked" });
    assert_wire(
        &IntegrationsHealth {
            github: GithubHealth {
                workspace_token: true,
                app_configured: false,
                webhook_secret: true,
                connected: 3,
                app_tokens: 1,
                deliveries_24h: 12,
                disconnected: vec![issue()],
                last_errors: vec![],
                fetch_errors: vec![],
            },
            google: GoogleHealth {
                configured: true,
                connected: 2,
                push_enabled: false,
                push_channels: 0,
                disconnected: vec![],
                entry_errors: vec![],
                expiring: vec![PushChannelExpiry {
                    user_id: 7,
                    expires_at: None,
                    error: None,
                }],
            },
            fizzy: FizzyHealth {
                configured: false,
                note: Some("No Fizzy integration is configured in this workspace.".into()),
            },
            agent_delivery: DeliveryHealth {
                pending: 0,
                failed_24h: 1,
                recent_errors: vec![issue()],
            },
            email: EmailHealth {
                enabled: true,
                rooms_with_addresses: 1,
            },
        },
        json!({
            "github": {
                "workspaceToken": true,
                "appConfigured": false,
                "webhookSecret": true,
                "connected": 3,
                "appTokens": 1,
                "deliveries24h": 12,
                "disconnected": [issue_json],
                "lastErrors": [],
                "fetchErrors": []
            },
            "google": {
                "configured": true,
                "connected": 2,
                "pushEnabled": false,
                "pushChannels": 0,
                "disconnected": [],
                "entryErrors": [],
                "expiring": [{ "userId": 7, "expiresAt": null, "error": null }]
            },
            "fizzy": {
                "configured": false,
                "note": "No Fizzy integration is configured in this workspace."
            },
            "agentDelivery": { "pending": 0, "failed24h": 1, "recentErrors": [issue_json] },
            "email": { "enabled": true, "roomsWithAddresses": 1 }
        }),
    );
}

#[test]
fn the_welcome_settings_and_what_a_viewer_reads() {
    assert_wire(
        &WelcomeAdmin {
            message: "Say **hi**".into(),
            rooms: vec![
                WelcomeRoomEdit {
                    room_id: Some(3),
                    keep: None,
                    emoji: Some("👋".into()),
                    description: "Introduce yourself".into(),
                },
                WelcomeRoomEdit {
                    room_id: None,
                    keep: Some("opaque".into()),
                    emoji: None,
                    description: "".into(),
                },
            ],
            guide: vec![
                GuideResourceEdit {
                    title: "Start here".into(),
                    emoji: None,
                    room_id: Some(3),
                    keep: None,
                    body: None,
                },
                GuideResourceEdit {
                    title: "Hours".into(),
                    emoji: Some("🕘".into()),
                    room_id: None,
                    keep: None,
                    body: Some("9 to 5".into()),
                },
            ],
            choices: vec![WelcomeRoomChoice {
                id: 3,
                name: "general".into(),
            }],
        },
        json!({
            "message": "Say **hi**",
            "rooms": [
                {"roomId": 3, "keep": null, "emoji": "👋", "description": "Introduce yourself"},
                {"roomId": null, "keep": "opaque", "emoji": null, "description": ""}
            ],
            "guide": [
                {"title": "Start here", "emoji": null, "roomId": 3, "keep": null, "body": null},
                {"title": "Hours", "emoji": "🕘", "roomId": null, "keep": null, "body": "9 to 5"}
            ],
            "choices": [{"id": 3, "name": "general"}]
        }),
    );
    // A section left out of the update stays as stored; `keep` may be left out of a row.
    assert_wire(
        &WelcomeUpdate {
            message: Some("Hi".into()),
            rooms: None,
            guide: None,
        },
        json!({"message": "Hi"}),
    );
    let update: WelcomeUpdate = serde_json::from_value(
        json!({"guide": [{"title": "T", "emoji": null, "roomId": 3, "body": null}]}),
    )
    .unwrap();
    assert_eq!(update.message, None);
    assert_eq!(update.guide.unwrap()[0].keep, None);
    assert_wire(
        &WelcomeSettings {
            message: "Say **hi**".into(),
            rooms: vec![WelcomeRoom {
                room_id: 3,
                emoji: None,
                description: "".into(),
            }],
            guide: vec![GuideResource {
                title: "Start".into(),
                emoji: None,
                room_id: Some(3),
                body: None,
            }],
        },
        json!({
            "message": "Say **hi**",
            "rooms": [{"roomId": 3, "emoji": null, "description": ""}],
            "guide": [{"title": "Start", "emoji": null, "roomId": 3, "body": null}]
        }),
    );
    let card = WelcomeRoomCard {
        room_id: 3,
        name: "general".into(),
        emoji: None,
        description: "Introduce yourself".into(),
        joined: false,
    };
    assert_wire(
        &WorkspaceWelcome {
            name: "Smart Data".into(),
            description: "".into(),
            message_html: Some("<div class=\"markdown-body\"><p>Hi</p></div>".into()),
            rooms: vec![card],
            guide: vec![GuideEntry {
                title: "Start here".into(),
                emoji: None,
                body_html: None,
                room: Some(GuideRoom {
                    id: 3,
                    name: "general".into(),
                    joined: true,
                }),
            }],
            can_administer: false,
        },
        json!({
            "name": "Smart Data",
            "description": "",
            "messageHtml": "<div class=\"markdown-body\"><p>Hi</p></div>",
            "rooms": [{"roomId": 3, "name": "general", "emoji": null, "description": "Introduce yourself", "joined": false}],
            "guide": [{
                "title": "Start here",
                "emoji": null,
                "bodyHtml": null,
                "room": {"id": 3, "name": "general", "joined": true}
            }],
            "canAdminister": false
        }),
    );
}
