use arbitrate_core::config::PushWebhook;
use arbitrate_tools::routines::webhook::{PushService, validate};

#[test]
fn feishu_ignores_url_and_requires_credentials_and_known_receive_types() {
    let target = PushWebhook {
        url: "file:///ignored".into(),
        format: "feishu".into(),
        app_id: "app".into(),
        app_secret: "secret".into(),
        receive_id: "recipient".into(),
        ..Default::default()
    };
    assert!(validate(&target).is_ok());
    assert!(PushService::new(std::slice::from_ref(&target)).is_some());
    for receive_id_type in ["chat_id", "open_id", "user_id", "union_id", "email"] {
        assert!(
            validate(&PushWebhook {
                receive_id_type: receive_id_type.into(),
                ..target.clone()
            })
            .is_ok()
        );
    }
    for target in [
        PushWebhook {
            app_id: " ".into(),
            ..target.clone()
        },
        PushWebhook {
            app_secret: " ".into(),
            ..target.clone()
        },
        PushWebhook {
            receive_id: " ".into(),
            ..target.clone()
        },
        PushWebhook {
            receive_id_type: "invalid".into(),
            ..target
        },
    ] {
        assert!(validate(&target).is_ok());
        assert!(PushService::new(&[target]).is_none());
    }
}
