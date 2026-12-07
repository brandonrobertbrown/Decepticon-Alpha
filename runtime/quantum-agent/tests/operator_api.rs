use decepticon_quantum_runtime::{operator_api, role_registry};
use serde_json::json;
use sha2::{Digest, Sha256};

async fn serve() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, operator_api::routes()).await.unwrap();
    });
    (address, server)
}

#[tokio::test]
async fn role_purpose_route_matches_the_existing_client_contract() {
    let (address, server) = serve().await;
    let client = reqwest::Client::new();

    for (role, purpose) in [
        ("soundwave", "planning"),
        ("blue_cell", "observation"),
        ("recon", "execution"),
        ("autohunt", "execution"),
        ("unknown-plugin", "execution"),
    ] {
        let response = client
            .get(format!("http://{address}/_decepticon/roles/{role}/purpose"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK, "role {role}");
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap(),
            json!({"role": role, "purpose": purpose})
        );
    }

    for role in [
        "not%20valid".to_owned(),
        "a".repeat(129),
        "%C3%A9".to_owned(),
    ] {
        let response = client
            .get(format!("http://{address}/_decepticon/roles/{role}/purpose"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    }
    server.abort();
}

#[tokio::test]
async fn plugin_declared_purpose_is_reported_over_the_default() {
    let name = "fixture-http-planner";
    role_registry::unregister(name);
    role_registry::register(name, role_registry::AgentPurpose::Planning).unwrap();

    let (address, server) = serve().await;
    let client = reqwest::Client::new();
    let response = client
        .get(format!("http://{address}/_decepticon/roles/{name}/purpose"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        json!({"role": name, "purpose": "planning"})
    );

    server.abort();
    role_registry::unregister(name);
}

fn reviewed_roe() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "engagement_name": "ACME Corp External Assessment 2026-Q1",
        "client": "ACME Corp",
        "start_date": "2026-10-17",
        "end_date": "2026-10-18",
        "engagement_type": "external",
        "testing_window": "Mon-Fri 09:00-18:00 UTC",
        "in_scope": [{"target": "127.0.0.1", "type": "ip-range"}],
        "authorization_reference": "Synthetic local fixture",
        "extension": {"retain_original_bytes": true}
    }))
    .unwrap()
}

#[tokio::test]
async fn roe_validation_reports_byte_identity_without_provisioning() {
    let (address, server) = serve().await;
    let client = reqwest::Client::new();
    let body = reviewed_roe();

    let response = client
        .post(format!("http://{address}/_decepticon/roe/validate"))
        .header("content-type", "application/json")
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let digest = data_encoding::HEXLOWER.encode(&Sha256::digest(&body));
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        json!({"sha256": digest, "engagement_name": "ACME Corp External Assessment 2026-Q1"})
    );
    server.abort();
}

#[tokio::test]
async fn roe_validation_rejects_invalid_and_oversized_documents() {
    let (address, server) = serve().await;
    let client = reqwest::Client::new();

    // Missing a canonical field.
    for field in ["client", "testing_window", "engagement_type"] {
        let mut document: serde_json::Value = serde_json::from_slice(&reviewed_roe()).unwrap();
        document.as_object_mut().unwrap().remove(field);
        let response = client
            .post(format!("http://{address}/_decepticon/roe/validate"))
            .json(&document)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            "missing {field}"
        );
    }

    // Blank operator declarations.
    for field in ["engagement_name", "authorization_reference"] {
        let mut document: serde_json::Value = serde_json::from_slice(&reviewed_roe()).unwrap();
        document[field] = json!("  ");
        let response = client
            .post(format!("http://{address}/_decepticon/roe/validate"))
            .json(&document)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            "blank {field}"
        );
    }

    // Empty scope.
    let mut document: serde_json::Value = serde_json::from_slice(&reviewed_roe()).unwrap();
    document["in_scope"] = json!([]);
    let response = client
        .post(format!("http://{address}/_decepticon/roe/validate"))
        .json(&document)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);

    // Unknown engagement_type value.
    let mut document: serde_json::Value = serde_json::from_slice(&reviewed_roe()).unwrap();
    document["engagement_type"] = json!("not-a-type");
    let response = client
        .post(format!("http://{address}/_decepticon/roe/validate"))
        .json(&document)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);

    // Invalid sensitive value is not echoed back.
    let mut document: serde_json::Value = serde_json::from_slice(&reviewed_roe()).unwrap();
    document["client"] = json!({"sensitive": "do-not-reflect-this-value"});
    let response = client
        .post(format!("http://{address}/_decepticon/roe/validate"))
        .json(&document)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        !response
            .text()
            .await
            .unwrap()
            .contains("do-not-reflect-this-value"),
        "invalid value must not be echoed"
    );

    // Over the 1 MiB streamed limit.
    let response = client
        .post(format!("http://{address}/_decepticon/roe/validate"))
        .body(vec![b' '; 1_048_576 + 1])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);

    server.abort();
}

#[tokio::test]
async fn bundles_list_and_toggle_follow_the_plugins_contract() {
    let (address, server) = serve().await;
    let client = reqwest::Client::new();

    let listing = client
        .get(format!("http://{address}/_decepticon/bundles"))
        .send()
        .await
        .unwrap();
    assert_eq!(listing.status(), reqwest::StatusCode::OK);
    let body = listing.json::<serde_json::Value>().await.unwrap();
    let bundles = body["bundles"].as_array().unwrap();
    assert_eq!(bundles.len(), 2);
    let standard = bundles.iter().find(|b| b["name"] == "standard").unwrap();
    let plugins = bundles.iter().find(|b| b["name"] == "plugins").unwrap();
    assert_eq!(standard["enabled"], json!(true));
    assert_eq!(plugins["enabled"], json!(false));
    assert_eq!(standard["graphs"].as_array().unwrap().len(), 21);
    assert_eq!(plugins["graphs"].as_array().unwrap().len(), 6);

    // Unknown bundle → 404.
    let unknown = client
        .post(format!("http://{address}/_decepticon/bundles/nope/enable"))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), reqwest::StatusCode::NOT_FOUND);

    // standard cannot be disabled → 400.
    let core = client
        .post(format!(
            "http://{address}/_decepticon/bundles/standard/disable"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(core.status(), reqwest::StatusCode::BAD_REQUEST);

    // Valid toggle is refused by the fixed-registry runtime → 501.
    let toggle = client
        .post(format!(
            "http://{address}/_decepticon/bundles/plugins/enable"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(toggle.status(), reqwest::StatusCode::NOT_IMPLEMENTED);

    server.abort();
}
