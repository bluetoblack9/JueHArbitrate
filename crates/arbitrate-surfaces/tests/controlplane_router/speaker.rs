use super::*;
use arbitrate_surfaces::controlplane::speaker::{Speaker, SpeakerConfig, VoiceTts};

#[derive(Default)]
struct Synthesis {
    frontend: Mutex<Option<Arc<FakeFrontend>>>,
    spoken: Mutex<Vec<String>>,
    fail: bool,
}
impl VoiceTts for Synthesis {
    fn synthesize<'a>(
        &'a self,
        _: CancelSignal,
        text: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(async move {
            let sent = self.frontend.lock().unwrap().as_ref().unwrap().sent();
            let mut spoken = self.spoken.lock().unwrap();
            assert_eq!(sent[spoken.len()].1.text, text);
            spoken.push(text.to_owned());
            if self.fail {
                Err("offline".into())
            } else {
                Ok(b"RIFFmockWAVE".to_vec())
            }
        })
    }
}

pub(super) fn router_real_speaker() {
    block_on(async {
        for (limit, fail, count) in [(3, false, 2), (1, false, 1), (3, true, 2)] {
            let stub = TempDir::new("speaker-stub");
            let home = TempDir::new("speaker-home");
            let project = TempDir::new("speaker-project");
            let tts = Arc::new(Synthesis {
                fail,
                ..Default::default()
            });
            let speaker = Speaker::new(SpeakerConfig {
                tts: Some(tts.clone()),
                limit,
                voice_dir: Some(home.path().join("audio")),
                usage_file: Some(home.path().join("usage")),
                ..Default::default()
            })
            .unwrap();
            let (router, fe, _) = build_router(
                &stub,
                &home,
                &[],
                |_| {},
                RouterConfig {
                    speaker: Some(Arc::new(speaker)),
                    ..Default::default()
                },
            );
            *tts.frontend.lock().unwrap() = Some(fe.clone());
            let (_stop, signal) = CancelSource::new();
            router
                .handle(
                    signal.clone(),
                    inbound(&format!("/bind {}", project.path().display()), "e1"),
                )
                .await;
            router.handle(signal, inbound("hello world", "e2")).await;
            let replies = fe.sent();
            assert_eq!(replies.len(), 2);
            assert!(replies[0].1.text.contains("已绑定"));
            assert_eq!(replies[1].1.text, "Hello hello world");
            assert_eq!(tts.spoken.lock().unwrap().len(), count);
        }
    });
}
