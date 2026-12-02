use axum::Router;
use axum::extract::Json;
use axum::routing::post;
use kaponir_core::Engine;
use kaponir_core::rules::{PublicPack, RuleFile};
use kaponir_proxy::{ProxyConfig, State};
use kaponir_vault::SqliteVault;
use serde_json::{Value, json};
use std::sync::Arc;

async fn listen(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}")
}

#[tokio::test]
async fn effect_path_pack_is_applied_before_the_request_reaches_the_provider() {
    let files = [
        "node_modules/effect/dist/internal/QxDeclarationFixture.d.ts",
        "node_modules/effect/dist/QxRuntimeFixture.js",
        "node_modules/effect/dist/assets/QxBundleFixture.json",
        "node_modules/effect/dist/QxLicenseFixture",
    ];
    let private = "/home/fixtureperson/privateproject/ConfidentialFixture.d.ts";
    let text = format!("see {} and {private}", files.join(" "));
    let (send, mut wire) = tokio::sync::mpsc::channel(2);
    let upstream = listen(Router::new().route(
        "/v1/chat/completions",
        post(move |Json(request): Json<Value>| async move {
            send.send(request).await.unwrap();
            Json(json!({"choices":[{"message":{"role":"assistant","content":"OK"}}]}))
        }),
    ))
    .await;
    for enabled in [false, true] {
        let rules = RuleFile {
            public_packs: if enabled {
                vec![PublicPack::EffectDistPathsV2]
            } else {
                Vec::new()
            },
            ..Default::default()
        };
        let mut builder = Engine::builder([9; 32]);
        for id in ["lang-en", "domain-tech", "domain-web"] {
            builder = builder.pack(kaponir_packs::builtin(id).unwrap());
        }
        for recognizer in kaponir_recognizers::builtin() {
            builder = builder.recognizer(recognizer);
        }
        let state = State::new(
            builder.lexicon(&rules.lexicon()).build().unwrap(),
            SqliteVault::open_in_memory(&[1; 32]).unwrap(),
            "fixture",
            ProxyConfig {
                openai_upstream: upstream.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        let proxy = listen(kaponir_proxy::router(Arc::new(state))).await;
        let response = reqwest::Client::new()
            .post(format!("{proxy}/v1/chat/completions"))
            .json(&json!({"model":"fixture","messages":[{"role":"user","content":text}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let sent = wire.recv().await.unwrap();
        let content = sent["messages"][0]["content"].as_str().unwrap();
        assert!(!content.contains("fixtureperson"));
        if enabled {
            for file in files {
                assert!(content.contains(file), "{content}");
            }
        }
    }
}
