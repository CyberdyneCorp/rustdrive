//! Two-step confirmation of permanent or public actions (phase 6, decision C8).
//!
//! The first request returns a preview and a single-use token bound to the actor, the target
//! and a hash of the request parameters (including the previewed cost or file count); the
//! second must present it. Only the token's SHA-256 is stored. A token that is reused, expired
//! or bound to another actor, target or parameters is refused (409 `confirmation_invalid`) and
//! nothing happens.

use uuid::Uuid;

use crate::Timestamp;
use crate::Winston;
use crate::ids::{SubjectId, TenantId};
use crate::ipfs::wire_enum;
use crate::link::TokenHash;

wire_enum! {
    /// The action a token confirms (`confirmation_tokens.action`).
    ConfirmationAction {
        /// `POST /v1/files/{fileId}/arweave`: a permanent upload.
        ArweaveArchive => "arweave.archive",
        /// `POST /v1/folders/{folderId}/site`: plaintext made public.
        SitePublish => "site.publish",
        /// A retention policy change that can delete content sooner (retention R3).
        RetentionPolicy => "retention.policy",
    }
}

/// A stored token (`confirmation_tokens`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmationToken {
    pub token_hash: TokenHash,
    pub tenant: TenantId,
    pub actor: SubjectId,
    pub action: ConfirmationAction,
    /// The file or folder the action targets; the tenant for its own retention policy.
    pub target: Uuid,
    /// SHA-256 of the canonical JSON of the request parameters and the previewed figures.
    pub params_hash: [u8; 32],
    /// The cost the preview showed, reserved as is on confirmation (an Arweave estimate);
    /// `None` when the preview shows none.
    pub cost: Option<Winston>,
    pub expires_at: Timestamp,
    pub used_at: Option<Timestamp>,
}

impl ConfirmationToken {
    /// Whether the token confirms exactly this action, by this actor, on this target, with
    /// these parameters, and is unused and unexpired at `now`.
    pub fn confirms(&self, expected: &Confirmation<'_>, now: Timestamp) -> bool {
        self.used_at.is_none()
            && now < self.expires_at
            && self.tenant == expected.tenant
            && &self.actor == expected.actor
            && self.action == expected.action
            && self.target == expected.target
            && self.params_hash == expected.params_hash
    }
}

/// What a caller presents a token for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Confirmation<'a> {
    pub tenant: TenantId,
    pub actor: &'a SubjectId,
    pub action: ConfirmationAction,
    pub target: Uuid,
    pub params_hash: [u8; 32],
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(at: Timestamp) -> ConfirmationToken {
        ConfirmationToken {
            token_hash: TokenHash([1; 32]),
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            actor: SubjectId::new("alice"),
            action: ConfirmationAction::SitePublish,
            target: Uuid::from_u128(2),
            params_hash: [3; 32],
            cost: None,
            expires_at: at + time::Duration::minutes(10),
            used_at: None,
        }
    }

    #[test]
    fn a_token_confirms_only_its_own_request_once_and_in_time() {
        let at = Timestamp::UNIX_EPOCH;
        let t = token(at);
        let alice = SubjectId::new("alice");
        let bob = SubjectId::new("bob");
        let request = Confirmation {
            tenant: t.tenant,
            actor: &alice,
            action: ConfirmationAction::SitePublish,
            target: t.target,
            params_hash: [3; 32],
        };
        assert!(t.confirms(&request, at));
        let expired = at + time::Duration::minutes(10);
        assert!(!t.confirms(&request, expired));
        let others = [
            Confirmation {
                actor: &bob,
                ..request
            },
            Confirmation {
                target: Uuid::from_u128(9),
                ..request
            },
            Confirmation {
                params_hash: [4; 32],
                ..request
            },
            Confirmation {
                action: ConfirmationAction::ArweaveArchive,
                ..request
            },
            Confirmation {
                tenant: TenantId::from_uuid(Uuid::from_u128(5)),
                ..request
            },
        ];
        for other in others {
            assert!(!t.confirms(&other, at), "{other:?}");
        }
        let used = ConfirmationToken {
            used_at: Some(at),
            ..t
        };
        assert!(!used.confirms(&request, at));
        assert_eq!(
            ConfirmationAction::parse("arweave.archive"),
            Some(ConfirmationAction::ArweaveArchive)
        );
    }
}
