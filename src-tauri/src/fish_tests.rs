use super::*;
use crate::{
    models::ModelManager,
    settings::{SecretString, TranscriptionSettings},
};
use tokio::net::TcpListener;

fn setup() -> (tempfile::TempDir, Session) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("session");
    std::fs::create_dir_all(dir.join("speech")).unwrap();
    let service = Arc::new(TranscriptionService::new(Arc::new(
        ModelManager::new(tmp.path().join("models")).unwrap(),
    )));
    (
        tmp,
        Session {
            dir,
            id: "session".into(),
            config: Arc::new(RwLock::new(RecordingTranscriptionConfig {
                transcription: TranscriptionSettings {
                    fish_enabled: true,
                    fish_key: SecretString::new("synthetic".into()),
                    ..Default::default()
                },
                translation: Default::default(),
            })),
            service,
            speaker: TranscriptSpeaker::Unknown,
            status: Arc::new(RwLock::new(RecordingStatus::default())),
        },
    )
}
#[tokio::test]
async fn stream_waits_for_ready_and_stores_only_final_speaker_turns() {
    let (_tmp, session) = tokio::task::spawn_blocking(setup).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel(2);
    tx.try_send(vec![0.5; FRAME]).unwrap();
    let server = async {
        let mut ws = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let cfg: Value =
            rmp_serde::from_slice(&ws.next().await.unwrap().unwrap().into_data()).unwrap();
        assert_eq!(cfg["type"], "config");
        assert_eq!(
            cfg["audio"],
            json!({"format":"pcm_s16le","sample_rate":16000,"channels":1})
        );
        assert_eq!(cfg["turn_detection"]["mode"], "vad");
        assert_eq!(cfg["results"]["speaker_turns"], true);
        assert!(timeout(Duration::from_millis(20), ws.next()).await.is_err());
        ws.send(encode(json!({"type":"session_started"})).unwrap())
            .await
            .unwrap();
        let frame = ws.next().await.unwrap().unwrap().into_data();
        assert!(frame.windows(3).any(|w| w == [0xc5, 5, 0]));
        assert!(frame.ends_with(&[0u8, 64].repeat(FRAME)));
        for msg in [
            json!({"type":"vad","score":0.8}),
            json!({"type":"draft","turn_index":0,"text":"<|speaker:0|> hello","speaker_turns":[{"speaker":"speaker:0"}]}),
        ] {
            ws.send(encode(msg).unwrap()).await.unwrap();
        }
        timeout(Duration::from_secs(2), async {
            while session.status.read().unwrap().fish_draft.is_empty() {
                tokio::task::yield_now().await
            }
        })
        .await
        .unwrap();
        assert_eq!(
            session.status.read().unwrap().fish_draft,
            "[speaker:0] hello"
        );
        assert_eq!(session.status.read().unwrap().vad_probability, 0.8);
        assert!(!session.dir.join("transcript.json").exists());
        drop(tx);
        let end: Value =
            rmp_serde::from_slice(&ws.next().await.unwrap().unwrap().into_data()).unwrap();
        assert_eq!(end["type"], "audio_done");
        for _ in 0..2 {
            ws.send(encode(json!({"type":"committed","turn_index":0,"audio_start_ms":5,"audio_end_ms":40,"language":"English","speaker_turns":[{"speaker":"speaker:0","text":"Hi"},{"speaker":"speaker:1","text":"Hello"}]})).unwrap()).await.unwrap();
        }
        ws.send(encode(json!({"type":"session_done"})).unwrap())
            .await
            .unwrap();
    };
    let client = async {
        let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}"))
            .await
            .unwrap();
        session.run(ws, rx).await.unwrap();
    };
    tokio::join!(server, client);
    let raw = std::fs::read_to_string(session.dir.join("transcript.json")).unwrap();
    assert!(!raw.contains("synthetic"));
    let doc: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(doc["segments"].as_array().unwrap().len(), 1);
    assert_eq!(
        doc["segments"][0]["text"],
        "[speaker:0] Hi\n[speaker:1] Hello"
    );
    assert_eq!(doc["segments"][0]["status"], "complete");
    assert_eq!(doc["segments"][0]["startMs"], 5);
    assert!(session.status.read().unwrap().fish_draft.is_empty());
    assert!(session.dir.join("speech/speech-000001.wav").exists());
}
#[test]
fn clips_pcm_and_preserves_partial_frames() {
    assert_eq!(pcm(&[-2., 0., 2.]), [1, 128, 0, 0, 255, 127]);
    let (tx, mut rx) = mpsc::channel(2);
    let mut stream = Stream {
        tx: Some(tx),
        thread: None,
        stop: None,
        status: Default::default(),
        pending: vec![],
    };
    stream.push(&[0.; 100]);
    assert!(rx.try_recv().is_err());
    stream.push(&[1.; 600]);
    assert_eq!(rx.try_recv().unwrap().len(), FRAME);
    stream.finish();
    assert_eq!(rx.try_recv().unwrap(), vec![1.; 60]);
}
#[tokio::test]
async fn server_error_does_not_echo_server_data() {
    let (_tmp, session) = tokio::task::spawn_blocking(setup).await.unwrap();
    let (client, server) = tokio::io::duplex(4096);
    use tokio_tungstenite::tungstenite::protocol::Role;
    let mut ws = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
    ws.send(encode(json!({"type":"error","message":"synthetic"})).unwrap())
        .await
        .unwrap();
    let (_tx, rx) = mpsc::channel(1);
    let result = session
        .run(
            WebSocketStream::from_raw_socket(client, Role::Client, None).await,
            rx,
        )
        .await;
    assert_eq!(result, Err("Fish Audio could not transcribe the stream."));
}
