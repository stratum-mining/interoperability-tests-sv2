use integration_tests_sv2::{
    mocks::{MockServer, ServerSetupConnection},
    utils::get_available_address,
};
use interoperability_tests_sv2::{
    app_type::AppType,
    client::TestClient,
    endpoint::Endpoint,
    scenarios::{
        mining::{
            new_extended_mining_job, new_mining_job, open_extended_mining_channel,
            open_standard_mining_channel,
        },
        ScenarioError, ScenarioFn, ScenarioReport,
    },
};
use stratum_apps::stratum_core::{
    common_messages_sv2::{Protocol, MESSAGE_TYPE_SETUP_CONNECTION},
    mining_sv2::{
        OpenExtendedMiningChannelOwned, OpenMiningChannelErrorOwned,
        OpenStandardMiningChannelOwned, MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL,
        MESSAGE_TYPE_OPEN_STANDARD_MINING_CHANNEL,
    },
    parsers_sv2::{AnyMessageOwned, MiningOwned},
};

const REQUIRES_EXTENDED_CHANNELS: u32 = 1 << 1;

async fn start_mining_mock(flags: u32) -> (MockServer, Endpoint) {
    let addr = get_available_address();
    let setup = ServerSetupConnection::new([(Protocol::MiningProtocol, flags)]);
    let server = MockServer::new(addr, Some(setup)).await;
    let endpoint = Endpoint {
        addr,
        app_type: AppType::MiningServer,
        user_identity: "interoperability_tests_sv2".to_string(),
    };
    (server, endpoint)
}

async fn respond_with_open_error(server: &MockServer, open_msg_type: u8, error_code: &str) {
    server
        .wait_for_message_type_and_clean_queue(0, MESSAGE_TYPE_SETUP_CONNECTION)
        .await;
    server.wait_for_message_type(0, open_msg_type).await;

    let request_id = match server.next_message(0) {
        Some((_, AnyMessageOwned::Mining(MiningOwned::OpenStandardMiningChannel(m)))) => {
            m.request_id
        }
        Some((_, AnyMessageOwned::Mining(MiningOwned::OpenExtendedMiningChannel(m)))) => {
            m.request_id
        }
        other => panic!("expected open channel request (0x{open_msg_type:02x}), got {other:?}"),
    };

    server
        .send(
            0,
            AnyMessageOwned::Mining(MiningOwned::OpenMiningChannelError(
                OpenMiningChannelErrorOwned {
                    request_id,
                    error_code: error_code.to_string().try_into().unwrap(),
                },
            )),
        )
        .await;
}

async fn assert_scenario_not_exercised(
    id: &'static str,
    scenario: ScenarioFn,
    flags: u32,
    open_msg_type: u8,
    error_code: &str,
) {
    let (server, endpoint) = start_mining_mock(flags).await;
    let run = tokio::spawn(scenario(endpoint));
    respond_with_open_error(&server, open_msg_type, error_code).await;

    let result = run.await.unwrap();
    match &result {
        Err(ScenarioError::NotExercised(reason)) => {
            assert!(
                reason.contains(error_code),
                "{id} (flags=0x{flags:x}): expected error_code {error_code:?} in reason, got: {reason}"
            );
        }
        other => {
            panic!("{id} (flags=0x{flags:x}): expected ScenarioError::NotExercised, got {other:?}")
        }
    }

    let report = ScenarioReport { id, result };
    assert!(
        !report.failed(),
        "{id} (flags=0x{flags:x}): refused channel open must not count as failed"
    );
}

#[tokio::test]
async fn standard_channel_scenarios_report_not_exercised_on_refusal() {
    let scenarios: [(&'static str, ScenarioFn); 3] = [
        ("M-OSMCS-1 request-id-echo", |e| {
            Box::pin(open_standard_mining_channel::request_id_echo(e))
        }),
        ("M-NMJ-1 first-message-after-open-is-job", |e| {
            Box::pin(new_mining_job::first_message_after_open_is_job(e))
        }),
        ("M-NMJ-2 first-job-is-future-job", |e| {
            Box::pin(new_mining_job::first_job_is_future_job(e))
        }),
    ];

    for (id, scenario) in scenarios {
        for flags in [0, REQUIRES_EXTENDED_CHANNELS] {
            assert_scenario_not_exercised(
                id,
                scenario,
                flags,
                MESSAGE_TYPE_OPEN_STANDARD_MINING_CHANNEL,
                "unknown-user",
            )
            .await;
        }
    }
}

#[tokio::test]
async fn extended_channel_scenarios_report_not_exercised_on_refusal() {
    let scenarios: [(&'static str, ScenarioFn); 3] = [
        ("M-OEMCS-1 request-id-echo", |e| {
            Box::pin(open_extended_mining_channel::request_id_echo(e))
        }),
        ("M-NEMJ-1 first-message-after-open-is-job", |e| {
            Box::pin(new_extended_mining_job::first_message_after_open_is_job(e))
        }),
        ("M-NEMJ-2 first-job-is-future-job", |e| {
            Box::pin(new_extended_mining_job::first_job_is_future_job(e))
        }),
    ];

    for (id, scenario) in scenarios {
        for flags in [0, REQUIRES_EXTENDED_CHANNELS] {
            assert_scenario_not_exercised(
                id,
                scenario,
                flags,
                MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL,
                "unsupported-min-extranonce-size",
            )
            .await;
        }
    }
}

#[tokio::test]
async fn open_standard_channel_returns_not_exercised_with_error_code() {
    let (server, endpoint) = start_mining_mock(0).await;
    let client = TestClient::connect(&endpoint).await.unwrap();

    let open = OpenStandardMiningChannelOwned {
        request_id: 7,
        user_identity: endpoint.user_identity.clone().try_into().unwrap(),
        nominal_hash_rate: 1_000_000.0,
        max_target: [0xff_u8; 32].into(),
    };
    let req = tokio::spawn(async move { client.open_standard_channel(open).await });
    respond_with_open_error(
        &server,
        MESSAGE_TYPE_OPEN_STANDARD_MINING_CHANNEL,
        "max-target-out-of-range",
    )
    .await;

    match req.await.unwrap() {
        Err(ScenarioError::NotExercised(reason)) => {
            assert!(
                reason.contains("max-target-out-of-range"),
                "expected error_code in reason, got: {reason}"
            );
        }
        other => panic!("expected ScenarioError::NotExercised, got {other:?}"),
    }
}

#[tokio::test]
async fn open_extended_channel_returns_error_and_m_oemcs_3_accepts_refusal() {
    let (server, endpoint) = start_mining_mock(0).await;
    let client = TestClient::connect(&endpoint).await.unwrap();

    let open = OpenExtendedMiningChannelOwned {
        request_id: 42,
        user_identity: endpoint.user_identity.clone().try_into().unwrap(),
        nominal_hash_rate: 1_000_000.0,
        max_target: [0xff_u8; 32].into(),
        min_extranonce_size: 4,
    };
    let req = tokio::spawn(async move { client.open_extended_channel(open).await });
    respond_with_open_error(
        &server,
        MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL,
        "min-extranonce-size-too-large",
    )
    .await;

    let err = req
        .await
        .unwrap()
        .expect("transport succeeded")
        .expect_err("expected OpenMiningChannelError");
    assert_eq!(err.request_id, 42);
    assert_eq!(
        err.error_code.as_utf8_or_hex(),
        "min-extranonce-size-too-large"
    );

    let (server, endpoint) = start_mining_mock(0).await;
    let scenario = tokio::spawn(open_extended_mining_channel::extranonce_size_at_least_min(
        endpoint,
    ));
    respond_with_open_error(
        &server,
        MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL,
        "min-extranonce-size-too-large",
    )
    .await;

    let detail = scenario
        .await
        .unwrap()
        .expect("M-OEMCS-3 should treat OpenMiningChannel.Error as compliant");
    assert!(
        detail
            .as_deref()
            .is_some_and(|d| d.contains("min-extranonce-size-too-large")),
        "unexpected detail: {detail:?}"
    );
}
