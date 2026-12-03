use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SwarmError {
    #[error("Managed board access denied")]
    Forbidden,
    #[error("Agent is paused")]
    AgentPaused,
    #[error("The worker no longer holds this lease")]
    LeaseLost,
    #[error("The operation conflicts with the current task or an earlier request")]
    Conflict,
    #[error("{0}")]
    Invalid(&'static str),
    #[error("These dependencies form a cycle")]
    Cycle(Vec<i64>),
    #[error("The remaining task budget is insufficient")]
    BudgetExhausted,
    #[error("This task is on a bureaucracy hold")]
    BureaucracyHold,
}

impl SwarmError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::AgentPaused => "agent_paused",
            Self::LeaseLost => "lease_lost",
            Self::Conflict => "conflict",
            Self::Invalid(_) => "invalid",
            Self::Cycle(_) => "dependency_cycle",
            Self::BudgetExhausted => "budget_exhausted",
            Self::BureaucracyHold => "bureaucracy_hold",
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::Forbidden | Self::AgentPaused => 403,
            Self::LeaseLost | Self::Conflict => 409,
            Self::Invalid(_) | Self::Cycle(_) | Self::BudgetExhausted | Self::BureaucracyHold => {
                422
            }
        }
    }
}

macro_rules! ledger_enum {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum $name { $($variant),+ }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }

        impl rusqlite::types::FromSql for $name {
            fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
                match value.as_str()? {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(rusqlite::types::FromSqlError::InvalidType),
                }
            }
        }
    };
}

ledger_enum!(Phase {
    Open => "open", Verifying => "verifying", Review => "review", Closed => "closed", Expired => "expired",
});
ledger_enum!(Stakes { Low => "low", Normal => "normal", High => "high" });
ledger_enum!(ReportKind {
    Done => "done", Partial => "partial", Infeasible => "infeasible", Failed => "failed", Blocked => "blocked",
});

#[derive(Debug, Clone, Copy)]
pub enum Transition {
    Claim,
    Renew,
    Release,
    Report(ReportKind, Stakes),
    Approve,
    Reopen,
    Deadline,
}

impl Phase {
    pub fn transition(self, transition: Transition) -> Result<Self, SwarmError> {
        use Phase::*;
        use Transition::*;
        match (self, transition) {
            (Open, Claim | Renew | Release) => Ok(Open),
            (Open, Report(ReportKind::Partial | ReportKind::Infeasible, _))
            | (Open, Report(ReportKind::Done, Stakes::High)) => Ok(Review),
            (Open, Report(ReportKind::Done, _)) | (Review, Approve) => Ok(Closed),
            (Open, Report(ReportKind::Blocked | ReportKind::Failed, _)) => Ok(Open),
            (Open, Deadline) => Ok(Expired),
            (Open | Verifying | Review | Closed | Expired, Reopen) => Ok(Open),
            _ => Err(SwarmError::Conflict),
        }
    }

    pub(super) fn projected_status(self, started: bool, held: bool) -> &'static str {
        match (self, started, held) {
            (Self::Closed, _, _) => "done",
            (Self::Open, true, false) => "in_progress",
            (Self::Open, false, false) => "planned",
            _ => "blocked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub obstacle: String,
    pub attempted: String,
    pub alternatives: String,
}

impl Evidence {
    pub fn validate(kind: ReportKind, evidence: Option<&Self>) -> Result<(), SwarmError> {
        if matches!(kind, ReportKind::Partial | ReportKind::Infeasible)
            && !evidence.is_some_and(|e| {
                [&e.obstacle, &e.attempted, &e.alternatives]
                    .iter()
                    .all(|field| !field.trim().is_empty())
            })
        {
            return Err(SwarmError::Invalid(
                "Evidence requires an obstacle, attempts and alternatives",
            ));
        }
        if evidence.is_some_and(|e| {
            [&e.obstacle, &e.attempted, &e.alternatives]
                .iter()
                .any(|field| field.len() > 16_384)
        }) {
            return Err(SwarmError::Invalid("Evidence fields are limited to 16 KiB"));
        }
        Ok(())
    }
}

pub(super) struct FenceBinding {
    pub task_id: i64,
    pub attempt: i64,
    pub generation: i64,
    pub agent_id: i64,
    pub epoch: i64,
    pub enrollment_generation: i64,
}

impl FenceBinding {
    fn authenticator(&self, secret: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key length");
        mac.update(b"smartfire/swarm/lease/v1\0");
        for value in [
            self.task_id,
            self.attempt,
            self.generation,
            self.agent_id,
            self.epoch,
            self.enrollment_generation,
        ] {
            mac.update(&value.to_be_bytes());
        }
        mac
    }

    pub fn sign(&self, secret: &[u8]) -> String {
        hex::encode(self.authenticator(secret).finalize().into_bytes())
    }

    pub fn verifies(&self, secret: &[u8], fence: &str) -> bool {
        let mut bytes = [0; 32];
        hex::decode_to_slice(fence, &mut bytes).is_ok()
            && self.authenticator(secret).verify_slice(&bytes).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Phase::*;
    use Transition::*;

    #[test]
    fn every_phase_transition() {
        let cases = [
            (Claim, [Some(Open), None, None, None, None]),
            (Renew, [Some(Open), None, None, None, None]),
            (Release, [Some(Open), None, None, None, None]),
            (Approve, [None, None, Some(Closed), None, None]),
            (Reopen, [Some(Open); 5]),
            (Deadline, [Some(Expired), None, None, None, None]),
        ];
        let phases = [Open, Verifying, Review, Closed, Expired];
        for (command, outcomes) in cases {
            for (phase, expected) in phases.into_iter().zip(outcomes) {
                assert_eq!(phase.transition(command).ok(), expected);
            }
        }
        for stakes in [Stakes::Low, Stakes::Normal, Stakes::High] {
            for (kind, expected) in [
                (
                    ReportKind::Done,
                    if stakes == Stakes::High {
                        Review
                    } else {
                        Closed
                    },
                ),
                (ReportKind::Infeasible, Review),
                (ReportKind::Partial, Review),
                (ReportKind::Failed, Open),
                (ReportKind::Blocked, Open),
            ] {
                for phase in phases {
                    assert_eq!(
                        phase.transition(Report(kind, stakes)).ok(),
                        (phase == Open).then_some(expected)
                    );
                }
            }
        }
    }

    #[test]
    fn evidence_and_fences_validate() {
        let mut evidence = Evidence {
            obstacle: "missing input".into(),
            attempted: "searched history".into(),
            alternatives: "ask owner".into(),
        };
        for kind in [ReportKind::Partial, ReportKind::Infeasible] {
            assert!(Evidence::validate(kind, None).is_err());
            assert!(Evidence::validate(kind, Some(&evidence)).is_ok());
        }
        evidence.attempted = " \n".into();
        assert!(Evidence::validate(ReportKind::Partial, Some(&evidence)).is_err());

        let mut binding = FenceBinding {
            task_id: 3,
            attempt: 2,
            generation: 5,
            agent_id: 4,
            epoch: 1,
            enrollment_generation: 7,
        };
        let fence = binding.sign(b"key");
        assert!(binding.verifies(b"key", &fence));
        assert!(!binding.verifies(b"other key", &fence));
        assert!(!binding.verifies(b"key", "00"));
        binding.generation += 1;
        assert!(!binding.verifies(b"key", &fence));
    }
}
