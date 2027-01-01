//! The protocol-major-2 gateway route and grant registry.
//!
//! Both the Axum router and the paired Noise proxy consume this table. Adding a
//! served route anywhere else would make paired access silently unroutable.

use serde::{Deserialize, Serialize};

pub const DEVICE_GRANT_HEADER: &str = "x-latch-device-grant";
/// Mac-local opaque controller id, injected by the loopback proxy on the fixed
/// internal hop so operation receipts and terminal resume grants can be scoped
/// to the device that made them. Trusted from loopback only.
pub const DEVICE_ID_HEADER: &str = "x-latch-device-id";

/// Access granted to a paired device and required by a gateway route.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Grant {
    /// Read discovery, sessions, and conversations.
    Observe,
    /// Also apply structured conversation actions.
    Interact,
    /// Also take the session's single terminal surface: write bytes and
    /// resize its pane. There is no lesser terminal grant — connecting a
    /// terminal steals whatever surface the session currently has.
    Control,
}

impl Grant {
    pub(crate) fn permits(self, required: Self) -> bool {
        matches!(
            (self, required),
            (Self::Control, _)
                | (Self::Interact, Self::Interact | Self::Observe)
                | (Self::Observe, Self::Observe)
        )
    }

    /// The grant's wire name (`observe`, `interact` or `control`), as sent in
    /// the device-grant header and bound into the enrollment comparison.
    pub const fn as_header_value(self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::Interact => "interact",
            Self::Control => "control",
        }
    }

    pub(crate) fn from_header_value(value: &str) -> Option<Self> {
        match value {
            "observe" => Some(Self::Observe),
            "interact" => Some(Self::Interact),
            "control" => Some(Self::Control),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouteId {
    Capabilities,
    Sessions,
    CreateSession,
    SavedChats,
    SavedChatStatus,
    ResumeSavedChat,
    Directories,
    SharedRoots,
    SharedDirectory,
    SharedFilePreview,
    Session,
    Preview,
    StopSession,
    Terminal,
    Conversation,
    ConversationPreview,
    Attachments,
    AgentModels,
    NotificationKey,
    GitRepositories,
    GitResolve,
    GitWorktreeOpen,
    GitWorktreeSummaries,
    GitWorktreeStatus,
    GitWorktreeDiff,
    GitStatus,
    GitDiff,
    GitBranches,
    GitStage,
    GitUnstage,
    GitCommit,
    GitCommitMessage,
    GitCommitMessageCancel,
    GitCreateBranch,
    GitSwitchBranch,
    GitReceipt,
    GitSync,
    GitFetch,
    GitFastForward,
    GitMerge,
    GitRebase,
    GitContinue,
    GitAbort,
    GitPushPreview,
    GitPush,
    GitPushReconcile,
    AttentionList,
    AttentionHistory,
    AttentionEvents,
    AttentionPreferences,
    AttentionIncident,
    AttentionAcknowledge,
    AttentionSetPreferences,
    /// Change whether the host sends completion alerts.
    AttentionSetCompletionAlerts,
    AttentionMuteSession,
    AttentionWatchSession,
    AttentionClear,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RouteSpec {
    pub id: RouteId,
    /// Axum registration path.
    pub pattern: &'static str,
    pub method: &'static str,
    pub required_grant: Grant,
    /// `Some(limit)` for the one kind of route whose body is a file rather
    /// than a small JSON document. The paired proxy buffers and inspects every
    /// other request whole, under its 32 KiB bound; a streamed route is
    /// authorized from its headers alone and then relays exactly its declared
    /// `Content-Length`, which may not exceed this limit.
    pub streamed_body_limit: Option<u64>,
}

/// Largest file the attachments route accepts. A phone photo re-encoded as
/// JPEG is a few megabytes; this leaves room for a screen recording or a PDF
/// without letting one request fill the disk.
pub const ATTACHMENT_MAX_BYTES: u64 = 25 * 1024 * 1024;

pub(crate) const ROUTES: &[RouteSpec] = &[
    RouteSpec {
        id: RouteId::SavedChats,
        pattern: "/v2/saved-chats",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::SavedChatStatus,
        pattern: "/v2/saved-chats/{chat_id}/resume",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::ResumeSavedChat,
        pattern: "/v2/saved-chats/{chat_id}/resume",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitCommitMessage,
        pattern: "/v2/git/commit-message",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitCommitMessageCancel,
        pattern: "/v2/git/commit-message/cancel",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    // Read-only in effect: the key only lets the Mac seal alerts *to* this
    // device, so the lowest grant that receives alerts may set it.
    RouteSpec {
        id: RouteId::NotificationKey,
        pattern: "/v2/notifications/key",
        method: "PUT",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::Capabilities,
        pattern: "/v2/capabilities",
        method: "GET",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::Sessions,
        pattern: "/v2/sessions",
        method: "GET",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::CreateSession,
        pattern: "/v2/sessions",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::Directories,
        pattern: "/v2/directories",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::SharedRoots,
        pattern: "/v2/files/roots",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::SharedDirectory,
        pattern: "/v2/files/directory",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::SharedFilePreview,
        pattern: "/v2/files/preview",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::Session,
        pattern: "/v2/sessions/{id}",
        method: "GET",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    // A capture, not an attach: reading the pane takes nothing from whoever
    // holds the surface, so an observing device may ask for it.
    RouteSpec {
        id: RouteId::Preview,
        pattern: "/v2/sessions/{id}/preview",
        method: "GET",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    // Stopping is a write against the hosted process, so it sits at the same
    // grant as taking the terminal: a device that may not send bytes into the
    // pane may not end what is running in it either.
    RouteSpec {
        id: RouteId::StopSession,
        pattern: "/v2/sessions/{id}/stop",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::Terminal,
        pattern: "/v2/sessions/{id}/terminal",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::Conversation,
        pattern: "/v2/sessions/{id}/conversation",
        method: "GET",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::ConversationPreview,
        pattern: "/v2/sessions/{id}/conversation/preview",
        method: "GET",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    // Placing a file in the workspace is part of sending a message, so it sits
    // at the composer's grant. The file lands only under the session's own
    // working directory, in one dedicated folder, under a name the gateway
    // chooses; an interacting device can already ask the agent to write
    // anything there, and this route can do strictly less.
    RouteSpec {
        id: RouteId::Attachments,
        pattern: "/v2/sessions/{id}/attachments",
        method: "POST",
        required_grant: Grant::Interact,
        streamed_body_limit: Some(ATTACHMENT_MAX_BYTES),
    },
    // The models an agent can start with matter only to a device that may
    // start one, so the list sits at the create route's grant.
    RouteSpec {
        id: RouteId::AgentModels,
        pattern: "/v2/agents/{agent}/models",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    // A repository's file names and contents are the Mac's files, so every
    // Git route, reading or changing, sits at the grant the folder browser
    // does: a device that may not browse folders may not read repositories,
    // and certainly may not change them.
    RouteSpec {
        id: RouteId::GitRepositories,
        pattern: "/v2/git/repositories",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitResolve,
        pattern: "/v2/git/resolve",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitStatus,
        pattern: "/v2/git/status",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitWorktreeOpen,
        pattern: "/v2/git/worktree/open",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitWorktreeSummaries,
        pattern: "/v2/git/worktree/summaries",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitWorktreeStatus,
        pattern: "/v2/git/worktree/status",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitWorktreeDiff,
        pattern: "/v2/git/worktree/diff",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitDiff,
        pattern: "/v2/git/diff",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitBranches,
        pattern: "/v2/git/branches",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    // Mutations. Each carries a device-scoped request id and answers with a
    // durable receipt; none takes a Git argument from the phone.
    RouteSpec {
        id: RouteId::GitStage,
        pattern: "/v2/git/stage",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitUnstage,
        pattern: "/v2/git/unstage",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitCommit,
        pattern: "/v2/git/commit",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitCreateBranch,
        pattern: "/v2/git/branches/create",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitSwitchBranch,
        pattern: "/v2/git/branches/switch",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    // Reading a receipt reveals what this device changed, so it sits with
    // the mutations; the handler scopes it to the requesting device.
    RouteSpec {
        id: RouteId::GitReceipt,
        pattern: "/v2/git/receipts/{id}",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    // Bringing other commits in. The preview reads only what the last fetch
    // left; fetching is its own explicit request, never a side effect.
    RouteSpec {
        id: RouteId::GitSync,
        pattern: "/v2/git/sync",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitFetch,
        pattern: "/v2/git/fetch",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitFastForward,
        pattern: "/v2/git/fast-forward",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitMerge,
        pattern: "/v2/git/merge",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitRebase,
        pattern: "/v2/git/rebase",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitContinue,
        pattern: "/v2/git/continue",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitAbort,
        pattern: "/v2/git/abort",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    // Pushing. The preview reads only what the last fetch left; the push and
    // the check of an uncertain push each contact the remote only because the
    // user asked, and none accepts a refspec or option from the phone.
    RouteSpec {
        id: RouteId::GitPushPreview,
        pattern: "/v2/git/push/preview",
        method: "GET",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitPush,
        pattern: "/v2/git/push",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::GitPushReconcile,
        pattern: "/v2/git/push/reconcile",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    // The shared attention inbox. Reading incidents, their history and the
    // journal is observing; the answers hold codes and session ids only,
    // never screen text. An acknowledgement only records that someone is
    // looking (it never resolves or approves anything), so it sits at
    // interact. Preferences, per-session settings and clearing change what
    // the owner is notified about or delete records, so they sit at control.
    // The static paths come before `{id}` so the table reads as the router
    // matches.
    RouteSpec {
        id: RouteId::AttentionList,
        pattern: "/v2/attention",
        method: "GET",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::AttentionHistory,
        pattern: "/v2/attention/history",
        method: "GET",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::AttentionEvents,
        pattern: "/v2/attention/events",
        method: "GET",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::AttentionPreferences,
        pattern: "/v2/attention/preferences",
        method: "GET",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::AttentionSetPreferences,
        pattern: "/v2/attention/preferences",
        method: "PUT",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::AttentionSetCompletionAlerts,
        pattern: "/v2/attention/preferences/completion-alerts",
        method: "PUT",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::AttentionClear,
        pattern: "/v2/attention/clear",
        method: "POST",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::AttentionMuteSession,
        pattern: "/v2/attention/sessions/{session}/mute",
        method: "PUT",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::AttentionWatchSession,
        pattern: "/v2/attention/sessions/{session}/watch",
        method: "PUT",
        required_grant: Grant::Control,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::AttentionIncident,
        pattern: "/v2/attention/{id}",
        method: "GET",
        required_grant: Grant::Observe,
        streamed_body_limit: None,
    },
    RouteSpec {
        id: RouteId::AttentionAcknowledge,
        pattern: "/v2/attention/{id}/acknowledge",
        method: "POST",
        required_grant: Grant::Interact,
        streamed_body_limit: None,
    },
];

/// Resolve one concrete HTTP target against the shared route table.
pub(crate) fn route_for(method: &str, target: &str) -> Option<(RouteSpec, Grant)> {
    let path = target.split('?').next().unwrap_or(target);
    let spec = ROUTES
        .iter()
        .copied()
        .find(|spec| spec.method == method && path_matches(spec.pattern, path))?;
    Some((spec, spec.required_grant))
}

fn path_matches(pattern: &str, path: &str) -> bool {
    let pattern = pattern.split('/').filter(|part| !part.is_empty());
    let path = path.split('/').filter(|part| !part.is_empty());
    let mut path = path.peekable();
    for expected in pattern {
        let Some(actual) = path.next() else {
            return false;
        };
        if expected.starts_with('{') {
            if actual.is_empty() {
                return false;
            }
        } else if expected != actual {
            return false;
        }
    }
    path.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_resolves_every_v2_route_and_grant() {
        let cases = [
            ("/v2/capabilities", Grant::Observe),
            ("/v2/sessions", Grant::Observe),
            ("/v2/directories", Grant::Control),
            ("/v2/directories?path=%2FUsers%2Fperson", Grant::Control),
            ("/v2/sessions/ses_1", Grant::Observe),
            ("/v2/sessions/ses_1/preview", Grant::Observe),
            (
                "/v2/sessions/ses_1/preview?scrollbackLines=40",
                Grant::Observe,
            ),
            ("/v2/sessions/ses_1/terminal", Grant::Control),
            // No query string lowers the terminal's grant: an observing device
            // cannot take the surface by asking for a gentler mode.
            (
                "/v2/sessions/ses_1/terminal?cols=80&mode=read-only",
                Grant::Control,
            ),
            ("/v2/sessions/ses_1/conversation", Grant::Observe),
            ("/v2/sessions/ses_1/conversation/preview", Grant::Observe),
            ("/v2/agents/claude/models", Grant::Control),
        ];
        let notification_key = ROUTES
            .iter()
            .find(|route| route.id == RouteId::NotificationKey)
            .expect("notification key route");
        assert_eq!(notification_key.method, "PUT");
        assert_eq!(notification_key.required_grant, Grant::Observe);
        for (target, expected) in cases {
            assert_eq!(
                route_for("GET", target).map(|(_, grant)| grant),
                Some(expected)
            );
        }
        assert_eq!(
            route_for("POST", "/v2/sessions").map(|(_, grant)| grant),
            Some(Grant::Control)
        );
        assert_eq!(
            route_for("POST", "/v2/sessions/ses_1/stop").map(|(_, grant)| grant),
            Some(Grant::Control)
        );
        // Stopping is a POST and nothing else: a GET must not end a session.
        assert!(route_for("GET", "/v2/sessions/ses_1/stop").is_none());
        assert!(route_for("POST", "/v2/sessions/ses_1/conversation").is_none());
        assert_eq!(
            route_for("POST", "/v2/sessions/ses_1/attachments?name=a.png").map(|(_, grant)| grant),
            Some(Grant::Interact)
        );
        assert!(route_for("GET", "/v2/sessions/ses_1/attachments").is_none());
        assert!(route_for("POST", "/v2/agents/claude/models").is_none());
        assert!(route_for("GET", "/v2/agents/claude").is_none());
    }

    /// Every Git read is a GET at the control grant, whatever its query
    /// says, and nothing else under `/v2/git` is routable.
    #[test]
    fn git_reads_are_gets_and_require_control() {
        for target in [
            "/v2/git/repositories",
            "/v2/git/resolve?path=%2FUsers%2Fperson%2Frepo",
            "/v2/git/status?path=%2FUsers%2Fperson%2Frepo",
            "/v2/git/diff?path=%2Fr&file=61&area=staged",
            "/v2/git/diff?path=%2Fr&file=61&area=unstaged&cursor=v1-00-1",
            "/v2/git/worktree/open?path=%2Fr",
            "/v2/git/worktree/summaries?worktreeRefs=opaque",
            "/v2/git/worktree/status?worktreeRef=opaque",
            "/v2/git/worktree/diff?worktreeRef=opaque&file=61&area=unstaged",
        ] {
            assert_eq!(
                route_for("GET", target).map(|(_, grant)| grant),
                Some(Grant::Control),
                "{target}"
            );
        }
        for method in ["POST", "PUT", "DELETE"] {
            for path in [
                "/v2/git/repositories",
                "/v2/git/resolve",
                "/v2/git/status",
                "/v2/git/diff",
                "/v2/git/worktree/open",
                "/v2/git/worktree/summaries",
                "/v2/git/worktree/status",
                "/v2/git/worktree/diff",
            ] {
                assert!(route_for(method, path).is_none(), "{method} {path}");
            }
        }
        for target in [
            "/v2/git",
            "/v2/git/fetch",
            "/v2/git/status/extra",
            "/v2/git/commit",
            "/v2/git/stage",
            "/v2/git/branches/switch",
            "/v2/git/receipts",
        ] {
            assert!(route_for("GET", target).is_none(), "{target}");
        }
        for grant in [Grant::Observe, Grant::Interact] {
            for target in [
                "/v2/git/repositories",
                "/v2/git/resolve",
                "/v2/git/status",
                "/v2/git/diff",
            ] {
                let (_, required) = route_for("GET", target).unwrap();
                assert!(
                    !grant.permits(required),
                    "{grant:?} must not reach {target}"
                );
            }
        }
    }

    /// Every Git mutation is a POST at the control grant and the receipt
    /// lookup a GET at the same grant; observing and interacting devices
    /// reach none of them, and none of them streams a body past the proxy.
    #[test]
    fn git_mutations_are_posts_and_require_control() {
        let posts = [
            "/v2/git/stage",
            "/v2/git/unstage",
            "/v2/git/commit",
            "/v2/git/branches/create",
            "/v2/git/branches/switch",
            "/v2/git/fetch",
            "/v2/git/fast-forward",
            "/v2/git/merge",
            "/v2/git/rebase",
            "/v2/git/continue",
            "/v2/git/abort",
            "/v2/git/push",
            "/v2/git/push/reconcile",
        ];
        for target in posts {
            let (spec, grant) = route_for("POST", target).expect(target);
            assert_eq!(grant, Grant::Control, "{target}");
            assert_eq!(spec.streamed_body_limit, None, "{target}");
            for method in ["GET", "PUT", "DELETE"] {
                assert!(route_for(method, target).is_none(), "{method} {target}");
            }
        }
        let reads = [
            "/v2/git/branches?path=%2Fr",
            "/v2/git/receipts/0b7c2f4e-9a7d-4a8e-9c1e-2f3a4b5c6d7e",
            "/v2/git/sync?path=%2Fr",
            "/v2/git/sync?path=%2Fr&cursor=v1-abc-50",
            "/v2/git/push/preview?path=%2Fr",
            "/v2/git/push/preview?path=%2Fr&remote=origin&destination=main&cursor=p1-a-b-50",
        ];
        for target in reads {
            assert_eq!(
                route_for("GET", target).map(|(_, grant)| grant),
                Some(Grant::Control),
                "{target}"
            );
        }
        assert!(route_for(
            "POST",
            "/v2/git/receipts/0b7c2f4e-9a7d-4a8e-9c1e-2f3a4b5c6d7e"
        )
        .is_none());
        assert!(route_for("POST", "/v2/git/branches").is_none());
        assert!(route_for("POST", "/v2/git/push/preview").is_none());
        assert!(route_for("GET", "/v2/git/push").is_none());
        assert!(route_for("GET", "/v2/git/push/reconcile").is_none());
        assert!(route_for("POST", "/v2/git/push/force").is_none());
        assert!(route_for("POST", "/v2/git/branches/delete").is_none());
        assert!(route_for("POST", "/v2/git/clean").is_none());
        assert!(route_for("POST", "/v2/git/reset").is_none());
        assert!(route_for("POST", "/v2/git/pull").is_none());
        assert!(route_for("POST", "/v2/git/stash").is_none());
        assert!(route_for("POST", "/v2/git/sync").is_none());
        assert!(route_for("GET", "/v2/git/fetch").is_none());
        for grant in [Grant::Observe, Grant::Interact] {
            for target in posts {
                let (_, required) = route_for("POST", target).unwrap();
                assert!(
                    !grant.permits(required),
                    "{grant:?} must not reach {target}"
                );
            }
            for target in reads {
                let (_, required) = route_for("GET", target).unwrap();
                assert!(
                    !grant.permits(required),
                    "{grant:?} must not reach {target}"
                );
            }
        }
    }

    /// Only the attachments route streams its body. Every other request stays
    /// inside the proxy's whole-request buffer, where it is inspected before a
    /// byte reaches the gateway.
    #[test]
    fn only_the_attachments_route_streams_a_body() {
        for spec in ROUTES {
            let expected = matches!(spec.id, RouteId::Attachments).then_some(ATTACHMENT_MAX_BYTES);
            assert_eq!(spec.streamed_body_limit, expected, "{}", spec.pattern);
        }
    }
}
