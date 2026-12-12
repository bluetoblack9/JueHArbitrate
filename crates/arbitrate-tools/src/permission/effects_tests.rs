use super::*;
use crate::callbacks::ApprovalFuture;
use std::sync::atomic::{AtomicUsize, Ordering};

fn policy(pref: Preference) -> Arc<Policy> {
    Arc::new(Policy::new(std::env::temp_dir(), pref).expect("temporary directory"))
}

fn action(kind: Kind) -> Action {
    Action {
        kind,
        path: None,
        command: Some("printf fixture".into()),
        read_only: false,
        display: Display {
            skill_name: Some("fixture".into()),
            ..Display::default()
        },
    }
}

struct AllowKind(AtomicUsize);

impl ApprovalCallback for AllowKind {
    fn approve<'a>(&'a self, _: &'a ApprovalRequest) -> ApprovalFuture<'a> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(ApprovalDecision::AllowKindForSession) })
    }
}

#[tokio::test]
async fn effect_permit_is_revoked_and_does_not_fire_legacy_checkpoint() {
    let policy = policy(Preference::Yolo);
    let calls = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::clone(&calls);
    policy.set_on_destructive(Some(Arc::new(move |_| {
        recorded.fetch_add(1, Ordering::SeqCst);
    })));

    let bash = action(Kind::Bash);
    let permit = policy.authorize_effect(&bash).await.expect("approved");
    assert_eq!(permit.cwd(), policy.cwd());
    permit.verify().expect("same policy generation");
    policy.check(&bash).await.expect("legacy check");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    policy.set_workflow(Workflow::PlanAnalyze);
    assert!(permit.verify().expect_err("revoked").is_denied());
}

#[tokio::test]
async fn stage_and_force_require_their_own_approval() {
    let policy = policy(Preference::Ask);
    let cb = Arc::new(AllowKind(AtomicUsize::new(0)));
    policy.set_approval_callback(Some(cb.clone()));
    let skill = action(Kind::SkillInstall);

    policy.authorize_skill_stage(&skill).await.expect("stage");
    assert!(!policy.always_allowed(Kind::SkillInstall));
    policy
        .authorize_skill_commit(&skill, false)
        .await
        .expect("install");
    assert!(policy.always_allowed(Kind::SkillInstall));
    policy
        .authorize_skill_commit(&skill, false)
        .await
        .expect("cached install");
    policy
        .authorize_skill_stage(&skill)
        .await
        .expect("stage again");
    policy
        .authorize_skill_commit(&skill, true)
        .await
        .expect("forced install");
    assert_eq!(cb.0.load(Ordering::SeqCst), 4);
}

#[test]
fn automatic_effects_depend_on_workflow() {
    let policy = policy(Preference::Deny);
    assert_eq!(policy.allow_automatic_effect(|| 5), Some(5));
    policy.set_workflow(Workflow::PlanAnalyze);
    assert_eq!(
        policy.allow_automatic_effect(|| panic!("write in analyze mode")),
        None::<u8>
    );
}

#[tokio::test]
async fn file_change_preflight_rejects_outside_preapproval_and_stale_preview() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let policy = Arc::new(Policy::new(root, Preference::Ask).unwrap());
    policy.set_workflow(Workflow::PlanExecute);
    policy.set_pre_approved(true);
    let outside = policy
        .prepare_path(root.join("../arbitrate-policy-outside"))
        .unwrap();
    assert!(policy.preflight_file_change(&outside).is_err());
    policy.set_pref(Preference::Yolo);
    let preview = policy
        .preflight_file_change(&outside)
        .expect("yolo preview");
    policy.set_pref(Preference::Yolo);
    let result = policy
        .approve_file_change(&outside, &action(Kind::Edit), &preview)
        .await;
    assert!(result.is_err());
}
