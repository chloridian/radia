use std::{assert_matches, net::SocketAddrV4, sync::mpsc as std_mpsc};

use llsd::{Map, Value, xml};
use reqwest::Url;
use tokio::sync::mpsc::error::TryRecvError;
use uuid::Uuid;

use super::*;
use crate::{
    circuit::LOGOUT_REPLY_TIMEOUT,
    event::Event::SimulatorMessage,
    fixtures::{
        event_queue::EventReceiver,
        http::{EventQueueTestServer, EventServerResponse, hold_response, request_line, response, seed_response},
        simulator,
        simulator::{acknowledgement, receive_message, receive_udp},
    },
};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

async fn neighbor_pressure_keeps_primary_live_inner() {
    let mut harness = Box::pin(connected_neighbor()).await;
    let second_neighbor = UdpSocket::bind("127.0.0.1:0").await.expect("bind second neighbor simulator");
    let second_endpoint = second_neighbor.local_addr().expect("second neighbor simulator address");
    let second_region = 0x2000_0000_0000_2000;
    announce_neighbor(&harness.primary, harness.primary_peer, second_endpoint, second_region, 31).await;
    let (use_circuit, second_peer) = receive(&second_neighbor).await;
    let use_circuit = Packet::decode(&use_circuit).expect("decode second neighbor UseCircuitCode");
    assert_eq!(use_circuit.sequence(), 1);
    assert_matches!(use_circuit.message(), Message::UseCircuitCode(_));
    second_neighbor.send_to(&ack(40, 1), second_peer).await.expect("ack second neighbor circuit");
    let second_id = timeout(WAIT, async {
        loop {
            match next_raw_event(&mut harness.events).await {
                Event::SimulatorConnected { simulator_id, region_handle: Some(region), endpoint }
                    if region == second_region && endpoint == second_endpoint =>
                {
                    break simulator_id;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("second neighbor should connect");

    let neighbor_budget = fill_neighbor_budget(&harness.packet_memory);
    let mut chat = test_fixture("chat_from_simulator.hex");
    chat[0] |= 0x40;
    set_sequence(&mut chat, 41);
    harness.neighbor.send_to(&chat, harness.neighbor_peer).await.expect("send neighbor payload under pressure");
    let mut second_chat = test_fixture("chat_from_simulator.hex");
    second_chat[0] |= 0x40;
    set_sequence(&mut second_chat, 51);
    second_neighbor.send_to(&second_chat, second_peer).await.expect("send second neighbor payload under pressure");
    harness.primary.send_to(&start_ping_packet(32, 7, 0), harness.primary_peer).await.expect("send primary ping under neighbor pressure");
    receive_message(&harness.primary, |message| matches!(message, Message::CompletePingCheck(ping) if ping.ping_id.ping_id == 7)).await;
    let mut coverage_changed = harness.coverage.subscribe();
    timeout(WAIT, async {
        loop {
            let snapshot = harness.coverage.snapshot();
            if [harness.neighbor_id, second_id].into_iter().all(|id| {
                snapshot.losses.iter().any(|loss| {
                    matches!(loss, CoverageLoss::Source(record)
                    if record.watermark.simulator_id == id
                        && record.watermark.source == CoverageSource::Lludp
                        && record.reason == CoverageLossReason::RetainedMemoryAdmission)
                })
            }) {
                break;
            }
            coverage_changed.changed().await.expect("coverage ledger remains active");
        }
    })
    .await
    .expect("both neighbor packets are rejected before memory recovery");
    assert_eq!(harness.packet_memory.global_available_bytes(), MAX_QUEUED_SIMULATOR_EVENT_BYTES - MAX_QUEUED_NEIGHBOR_EVENT_BYTES);
    drop(neighbor_budget);
    harness.neighbor.send_to(&start_ping_packet(42, 8, 0), harness.neighbor_peer).await.expect("fence first neighbor rejection");
    second_neighbor.send_to(&start_ping_packet(52, 9, 0), second_peer).await.expect("fence second neighbor rejection");
    let (_, first_acks) = simulator::receive_message_with_acknowledgements(
        &harness.neighbor,
        |message| matches!(message, Message::CompletePingCheck(ping) if ping.ping_id.ping_id == 8),
    )
    .await;
    let (_, second_acks) = simulator::receive_message_with_acknowledgements(
        &second_neighbor,
        |message| matches!(message, Message::CompletePingCheck(ping) if ping.ping_id.ping_id == 9),
    )
    .await;
    assert!(!first_acks.contains(&41), "first neighbor rejection must remain unacknowledged");
    assert!(!second_acks.contains(&51), "second neighbor rejection must remain unacknowledged");
    harness.neighbor.send_to(&chat, harness.neighbor_peer).await.expect("retry neighbor payload after budget recovery");
    second_neighbor.send_to(&second_chat, second_peer).await.expect("retry second neighbor payload after budget recovery");
    receive_ack(&harness.neighbor, 41).await;
    receive_ack(&second_neighbor, 51).await;
    assert!(harness.packet_memory.neighbor_available_bytes() < MAX_QUEUED_NEIGHBOR_EVENT_BYTES);
    timeout(WAIT, async {
        let mut first_delivered = false;
        let mut second_delivered = false;
        loop {
            match next_raw_event(&mut harness.events).await {
                SimulatorMessage { simulator_id, sequence: 41, .. } if simulator_id == harness.neighbor_id => first_delivered = true,
                SimulatorMessage { simulator_id, sequence: 51, .. } if simulator_id == second_id => second_delivered = true,
                _ => {}
            }
            if first_delivered && second_delivered {
                break;
            }
        }
    })
    .await
    .expect("both retries should publish their neighbor payloads");
    assert_eq!(harness.packet_memory.global_available_bytes(), MAX_QUEUED_SIMULATOR_EVENT_BYTES);
    assert_eq!(harness.packet_memory.neighbor_available_bytes(), MAX_QUEUED_NEIGHBOR_EVENT_BYTES);

    let packet_memory = harness.packet_memory.clone();
    harness.shutdown().await;
    assert_eq!(packet_memory.global_available_bytes(), MAX_QUEUED_SIMULATOR_EVENT_BYTES);
    assert_eq!(packet_memory.neighbor_available_bytes(), MAX_QUEUED_NEIGHBOR_EVENT_BYTES);
    assert_eq!(packet_memory.decode_slots_available(), 8);
}

async fn prepare_crossed_region_destination(
    neighbor: &UdpSocket,
    neighbor_endpoint: SocketAddr,
    region_handle: u64,
    session: &AgentSession,
    received_events: &mut EventReceiver,
) -> (SimulatorId, SocketAddr) {
    let (neighbor_packet, neighbor_peer) = receive_udp(neighbor).await;
    let neighbor_packet = Packet::decode(&neighbor_packet).expect("decode destination circuit");
    assert_matches!(neighbor_packet.message(), Message::UseCircuitCode(_));
    neighbor.send_to(&acknowledgement(40, neighbor_packet.sequence()), neighbor_peer).await.expect("ack destination circuit");
    let neighbor_id = loop {
        match timeout(TEST_TIMEOUT, received_events.recv()).await.expect("receive destination events").expect("event channel remains open")
        {
            Event::SimulatorConnected { simulator_id, endpoint, region_handle: Some(handle) }
                if endpoint == neighbor_endpoint && handle == region_handle =>
            {
                break simulator_id;
            }
            _ => {}
        }
    };
    let mut neighbor_handshake = test_fixture("region_handshake.hex");
    neighbor_handshake[0] |= 0x40;
    set_sequence(&mut neighbor_handshake, 41);
    neighbor.send_to(&neighbor_handshake, neighbor_peer).await.expect("send destination region handshake");
    let reply = receive_message(neighbor, |message| matches!(message, Message::RegionHandshakeReply(_))).await;
    neighbor.send_to(&acknowledgement(42, reply.sequence()), neighbor_peer).await.expect("ack destination handshake reply");
    let movement = receive_message(neighbor, |message| matches!(message, Message::CompleteAgentMovement(_))).await;
    neighbor.send_to(&acknowledgement(43, movement.sequence()), neighbor_peer).await.expect("ack destination movement request");
    let wrong_movement = Packet::new(
        44,
        Message::AgentMovementComplete(AgentMovementComplete {
            agent_data: AgentData { agent_id: session.agent_id, session_id: session.session_id },
            data: Data { region_handle: region_handle + 1, ..Default::default() },
            sim_data: SimData::default(),
        }),
    )
    .with_reliable()
    .encode()
    .expect("encode mismatched movement completion");
    neighbor.send_to(&wrong_movement, neighbor_peer).await.expect("send mismatched movement completion");
    let mut barrier = test_fixture("chat_from_simulator.hex");
    barrier[0] |= 0x40;
    set_sequence(&mut barrier, 45);
    neighbor.send_to(&barrier, neighbor_peer).await.expect("send post-movement barrier");
    loop {
        match timeout(TEST_TIMEOUT, received_events.recv())
            .await
            .expect("receive before destination promotion")
            .expect("event channel remains open")
        {
            SimulatorMessage { simulator_id, message: Message::ChatFromSimulator(_), .. } if simulator_id == neighbor_id => break,
            Event::SimulatorPromoted { .. } => panic!("mismatched movement completion must not promote the destination"),
            _ => {}
        }
    }
    (neighbor_id, neighbor_peer)
}

async fn promote_crossed_region(
    neighbor: &UdpSocket,
    neighbor_peer: SocketAddr,
    region_handle: u64,
    session: &AgentSession,
    primary_id: SimulatorId,
    neighbor_id: SimulatorId,
    received_events: &mut EventReceiver,
) {
    let matching_movement = Packet::new(
        46,
        Message::AgentMovementComplete(AgentMovementComplete {
            agent_data: AgentData { agent_id: session.agent_id, session_id: session.session_id },
            data: Data { region_handle, ..Default::default() },
            sim_data: SimData::default(),
        }),
    )
    .with_reliable()
    .encode()
    .expect("encode matching movement completion");
    neighbor.send_to(&matching_movement, neighbor_peer).await.expect("send matching movement completion");
    let (previous, promoted, promoted_endpoint) = loop {
        if let Event::SimulatorPromoted { previous_simulator_id, simulator_id, session, .. } =
            timeout(TEST_TIMEOUT, received_events.recv()).await.expect("receive destination promotion").expect("event channel remains open")
        {
            break (previous_simulator_id, simulator_id, session.simulator_address);
        }
    };
    assert_eq!(previous, primary_id);
    assert_eq!(promoted, neighbor_id);
    assert_eq!(promoted_endpoint, neighbor.local_addr().expect("destination simulator address"));
}

fn simulator_events(ip: [u8; 4], port: u16, agent_id: Uuid, seed: &Url) -> String {
    let simulator = Value::Map(Map::from([
        ("Handle".to_owned(), Value::Binary(0x1000_0000_0000_1000_u64.to_be_bytes().to_vec().into())),
        ("IP".to_owned(), Value::Binary(ip.to_vec().into())),
        ("Port".to_owned(), Value::Integer(i32::from(port))),
    ]));
    let enable = Value::Map(Map::from([
        ("message".to_owned(), Value::String("EnableSimulator".to_owned())),
        ("body".to_owned(), Value::Map(Map::from([("SimulatorInfo".to_owned(), Value::Array(vec![simulator]))]))),
    ]));
    let establish = Value::Map(Map::from([
        ("message".to_owned(), Value::String("EstablishAgentCommunication".to_owned())),
        (
            "body".to_owned(),
            Value::Map(Map::from([
                ("agent-id".to_owned(), Value::Uuid(agent_id)),
                (
                    "sim-ip-and-port".to_owned(),
                    Value::String(format!("{}:{}", ip.iter().map(u8::to_string).collect::<Vec<_>>().join("."), port)),
                ),
                ("seed-capability".to_owned(), Value::String(seed.to_string())),
            ])),
        ),
    ]));
    let batch = Value::Map(Map::from([("id".to_owned(), Value::Integer(1)), ("events".to_owned(), Value::Array(vec![enable, establish]))]));
    xml::to_string(&batch).expect("encode local LLSD event queue response")
}

fn crossed_region_events(agent_id: Uuid, session_id: Uuid, region_handle: u64, endpoint: SocketAddrV4, seed: &Url) -> String {
    let crossed_region = Value::Map(Map::from([
        ("message".to_owned(), Value::String("CrossedRegion".to_owned())),
        (
            "body".to_owned(),
            Value::Map(Map::from([
                (
                    "AgentData".to_owned(),
                    Value::Array(vec![Value::Map(Map::from([
                        ("AgentID".to_owned(), Value::Uuid(agent_id)),
                        ("SessionID".to_owned(), Value::Uuid(session_id)),
                    ]))]),
                ),
                (
                    "RegionData".to_owned(),
                    Value::Array(vec![Value::Map(Map::from([
                        ("RegionHandle".to_owned(), Value::Binary(region_handle.to_be_bytes().to_vec().into())),
                        ("SimIP".to_owned(), Value::Binary(endpoint.ip().octets().to_vec().into())),
                        ("SimPort".to_owned(), Value::Integer(i32::from(endpoint.port()))),
                        ("SeedCapability".to_owned(), Value::String(seed.to_string())),
                    ]))]),
                ),
            ])),
        ),
    ]));
    let batch = Value::Map(Map::from([("id".to_owned(), Value::Integer(1)), ("events".to_owned(), Value::Array(vec![crossed_region]))]));
    xml::to_string(&batch).expect("encode local CrossedRegion event")
}

#[tokio::test]
async fn neighbor_intro_precedes_udp_data() {
    let neighbor = UdpSocket::bind("127.0.0.1:0").await.expect("bind neighbor simulator");
    let endpoint = neighbor.local_addr().expect("neighbor simulator address");
    let simulator_id = SimulatorId::allocate().expect("allocate neighbor ID");
    let (event_sender, mut event_receiver) = mpsc::channel(4);
    let (shutdown_signal, shutdown) = watch::channel(false);
    let (neighbor_requests, _neighbor_request_receiver) = mpsc::channel(1);
    let (_command_sender, commands) = mpsc::channel(1);
    let connection =
        connect_test_neighbor(simulator_id, login_session(endpoint), 0x1000_0000_0000_1000).await.expect("connect neighbor circuit");
    let task = spawn(connection.run(event_sender, shutdown, neighbor_requests, commands, mpsc::channel(1).1, SimulatorMemoryBudget::new()));

    let (use_circuit, peer) = receive(&neighbor).await;
    assert_matches!(Packet::decode(&use_circuit).expect("decode circuit packet").message(), Message::UseCircuitCode(_));

    let mut chat = test_fixture("chat_from_simulator.hex");
    chat[0] |= 0x40;
    set_sequence(&mut chat, 41);
    neighbor.send_to(&chat, peer).await.expect("send data before circuit acknowledgement");
    receive_ack(&neighbor, 41).await;
    assert_eq!(event_receiver.try_recv().err(), Some(TryRecvError::Empty));

    neighbor.send_to(&ack(40, 1), peer).await.expect("ack neighbor circuit");
    assert_matches!(
        next_neighbor_event(&mut event_receiver).await,
        Event::SimulatorConnected { simulator_id: id, .. } if id == simulator_id
    );
    assert_matches!(
        next_neighbor_event(&mut event_receiver).await,
        Event::SimulatorMotionStatus { simulator_id: id, motion_status, .. } if id == simulator_id && motion_status.borrow().connected
    );
    assert_matches!(
        next_neighbor_event(&mut event_receiver).await,
        SimulatorMessage { simulator_id: id, sequence: 41, message: Message::ChatFromSimulator(_), .. } if id == simulator_id
    );

    shutdown_signal.send_replace(true);
    assert!(timeout(TEST_TIMEOUT, task).await.expect("neighbor stops").expect("neighbor task").is_ok());
}

#[tokio::test]
async fn neighbor_task_limit_preserves_current() {
    let primary = UdpSocket::bind("127.0.0.1:0").await.expect("bind primary simulator");
    let (application_events, mut received_events) = mpsc::channel(MAX_NEIGHBOR_CONNECTION_TASKS + 1);
    let (neighbor_events, _neighbor_event_receiver) = mpsc::channel::<SimulatorEvent>(MAX_NEIGHBOR_CONNECTION_TASKS + 1);
    let (_shutdown_signal, shutdown) = watch::channel(false);
    let mut connection = connect_runtime(login_session(primary.local_addr().expect("primary simulator address")), ResponseData::default())
        .await
        .expect("connect primary circuit");
    let _ = receive(&primary).await;

    let (neighbor_requests, _neighbor_request_receiver) = mpsc::channel(32);
    let mut run_state = RunState::new();
    let mut setup = PromotionSetup {
        state: &mut run_state,
        neighbor_requests,
        application_events: application_events.clone(),
        neighbor_events: neighbor_events.clone(),
        shutdown: shutdown.clone(),
        capability_events: mpsc::channel(1).0,
    };
    let target_region = 0x1000_0000_0000_1000;
    let mut sockets = Vec::with_capacity(MAX_NEIGHBOR_CONNECTION_TASKS + 1);
    let root_simulator_id = connection.state.simulator_id;

    for index in 0..MAX_NEIGHBOR_SIMULATORS {
        let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind neighbor simulator");
        let region_handle = if index == 0 { target_region } else { 0x2000_0000_0000_0000 + index as u64 };
        connection
            .state
            .start_neighbor(root_simulator_id, region_handle, socket.local_addr().expect("neighbor address"), None, &mut setup)
            .await
            .expect("start a neighbor circuit");
        let (bytes, _) = receive(&socket).await;
        assert_matches!(Packet::decode(&bytes).expect("decode neighbor bootstrap").message(), Message::UseCircuitCode(_));
        sockets.push(socket);
    }

    assert_eq!(current_neighbor_count(&connection.state), MAX_NEIGHBOR_SIMULATORS);
    assert_eq!(neighbor_connection_task_count(&connection.state), MAX_NEIGHBOR_SIMULATORS);
    let mut current_peer = None;
    for _ in 0..MAX_NEIGHBOR_SIMULATORS {
        let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind replacement simulator");
        let endpoint = socket.local_addr().expect("replacement address");
        connection
            .state
            .start_neighbor(root_simulator_id, target_region, endpoint, None, &mut setup)
            .await
            .expect("replace target neighbor");
        let (bytes, peer) = receive(&socket).await;
        assert_matches!(Packet::decode(&bytes).expect("decode replacement bootstrap").message(), Message::UseCircuitCode(_));
        current_peer = Some(peer);
        sockets.push(socket);
    }

    assert_eq!(current_neighbor_count(&connection.state), MAX_NEIGHBOR_SIMULATORS);
    assert_eq!(neighbor_connection_task_count(&connection.state), MAX_NEIGHBOR_CONNECTION_TASKS);
    let current_id = current_neighbor_for_region(&connection.state, target_region).expect("current target connection").0;
    let rejected = UdpSocket::bind("127.0.0.1:0").await.expect("bind rejected simulator");
    let rejected_endpoint = rejected.local_addr().expect("rejected endpoint");
    connection
        .state
        .start_neighbor(root_simulator_id, target_region, rejected_endpoint, None, &mut setup)
        .await
        .expect("reject a replacement at the task cap");

    assert_eq!(current_neighbor_for_region(&connection.state, target_region).expect("current target remains").0, current_id);
    assert_eq!(neighbor_connection_task_count(&connection.state), MAX_NEIGHBOR_CONNECTION_TASKS);
    let failure = loop {
        if let Event::SimulatorConnectFailed { simulator_id, region_handle, endpoint } =
            received_events.recv().await.expect("event channel remains open").into_event()
            && region_handle == target_region
            && endpoint == rejected_endpoint
        {
            break simulator_id;
        }
    };
    assert_ne!(failure, current_id);

    let current_socket = sockets.last().expect("last admitted target socket");
    current_socket
        .send_to(&start_ping_packet(200, 7, 0), current_peer.expect("target socket peer"))
        .await
        .expect("ping current target connection");
    assert_matches!(
        receive_message(current_socket, |message| matches!(message, Message::CompletePingCheck(_))).await.message(),
        Message::CompletePingCheck(message) if message.ping_id.ping_id == 7
    );
    let mut buffer = [0; 65_535];
    assert_matches!(rejected.try_recv_from(&mut buffer), Err(error) if error.kind() == ErrorKind::WouldBlock);

    for _ in 0..MAX_NEIGHBOR_SIMULATORS {
        let Some(Err(error)) = setup.state.connections.join_next().await else {
            panic!("replaced neighbor task should be joined as canceled");
        };
        assert!(error.is_cancelled());
        assert!(connection.state.mark_connection_task_joined(error.id()).is_some());
    }
    assert_eq!(neighbor_connection_task_count(&connection.state), MAX_NEIGHBOR_SIMULATORS);

    let recovered = UdpSocket::bind("127.0.0.1:0").await.expect("bind recovered simulator");
    let recovered_endpoint = recovered.local_addr().expect("recovered endpoint");
    connection
        .state
        .start_neighbor(root_simulator_id, target_region, recovered_endpoint, None, &mut setup)
        .await
        .expect("task capacity should recover after canceled workers are joined");
    let (bytes, _) = receive(&recovered).await;
    assert_matches!(Packet::decode(&bytes).expect("decode recovered neighbor").message(), Message::UseCircuitCode(_));
    assert_eq!(current_neighbor_count(&connection.state), MAX_NEIGHBOR_SIMULATORS);
    assert_eq!(neighbor_connection_task_count(&connection.state), MAX_NEIGHBOR_SIMULATORS + 1);
}

#[tokio::test]
async fn neighbor_simulator_limit_is_bounded() {
    let primary = UdpSocket::bind("127.0.0.1:0").await.expect("bind primary simulator");
    let (application_events, mut received_events) = mpsc::channel(MAX_NEIGHBOR_SIMULATORS + 1);
    let (neighbor_events, _neighbor_event_receiver) = mpsc::channel::<SimulatorEvent>(1);
    let (_shutdown_signal, shutdown) = watch::channel(false);
    let mut connection = connect_runtime(login_session(primary.local_addr().expect("primary simulator address")), ResponseData::default())
        .await
        .expect("connect primary circuit");
    let _ = receive(&primary).await;
    let root_simulator_id = connection.state.simulator_id;

    let (neighbor_requests, _neighbor_request_receiver) = mpsc::channel(32);
    let mut run_state = RunState::new();
    let mut setup = PromotionSetup {
        state: &mut run_state,
        neighbor_requests,
        application_events: application_events.clone(),
        neighbor_events: neighbor_events.clone(),
        shutdown: shutdown.clone(),
        capability_events: mpsc::channel(1).0,
    };
    let mut sockets = Vec::with_capacity(MAX_NEIGHBOR_SIMULATORS + 1);

    for index in 0..=MAX_NEIGHBOR_SIMULATORS {
        let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind neighbor simulator");
        let endpoint = socket.local_addr().expect("neighbor address");
        let region_handle = 0x1000_0000_0000_0000 + index as u64;
        connection
            .state
            .start_neighbor(root_simulator_id, region_handle, endpoint, None, &mut setup)
            .await
            .expect("process neighbor announcement");

        if index < MAX_NEIGHBOR_SIMULATORS {
            let (bytes, _) = receive(&socket).await;
            assert_matches!(Packet::decode(&bytes).expect("decode neighbor bootstrap").message(), Message::UseCircuitCode(_));
            sockets.push(socket);
        } else {
            assert_eq!(current_neighbor_count(&connection.state), MAX_NEIGHBOR_SIMULATORS);
            assert_eq!(neighbor_connection_task_count(&connection.state), MAX_NEIGHBOR_SIMULATORS);
            let rejected_endpoint = endpoint;
            let failure = timeout(WAIT, async {
                loop {
                    if let Event::SimulatorConnectFailed { simulator_id, region_handle: failed_region, endpoint } =
                        received_events.recv().await.expect("event channel remains open").into_event()
                        && failed_region == region_handle
                    {
                        break (simulator_id, endpoint);
                    }
                }
            })
            .await
            .expect("the 33rd unique simulator should be rejected");
            assert_eq!(failure.1, rejected_endpoint);
            assert!(current_neighbor_for_region(&connection.state, region_handle).is_none());
            assert_eq!(current_neighbor_count(&connection.state), MAX_NEIGHBOR_SIMULATORS);
            assert_eq!(neighbor_connection_task_count(&connection.state), MAX_NEIGHBOR_SIMULATORS);
            sockets.push(socket);
        }
    }

    setup.state.connections.abort_all();
    while setup.state.connections.join_next().await.is_some() {}
}

#[tokio::test]
async fn foreign_ids_are_unavailable() {
    let first = Box::pin(connected_neighbor()).await;
    let second = Box::pin(connected_neighbor()).await;

    assert_ne!(first.primary_id, second.primary_id);
    assert_matches!(send_targeted(&first.commands, second.primary_id, object_request()).await, Err(Error::SimulatorUnavailable));

    first.shutdown().await;
    second.shutdown().await;
}

#[tokio::test]
async fn stray_logout_keeps_session_running() {
    let primary = UdpSocket::bind("127.0.0.1:0").await.expect("bind primary simulator");
    let session = login_session(primary.local_addr().expect("primary simulator address"));
    let (commands, command_receiver) = mpsc::channel(COMMAND_CAPACITY);
    let (event_sender, mut events) = mpsc::channel(SESSION_EVENT_CAPACITY + PRIMARY_TERMINAL_EVENT_CAPACITY);
    let (disconnect_signal, disconnect_requested) = watch::channel(false);
    let client = spawn(run_session(session, commands.clone(), command_receiver, event_sender, disconnect_requested));

    let (_, primary_peer) = receive(&primary).await;
    primary.send_to(&ack(20, 1), primary_peer).await.expect("ack primary circuit");
    receive_message(&primary, |message| matches!(message, Message::CompleteAgentMovement(_))).await;
    primary.send_to(&ack(21, 2), primary_peer).await.expect("ack initial movement");

    let mut logout_reply = test_fixture("logout_reply.hex");
    logout_reply[0] |= 0x40;
    set_sequence(&mut logout_reply, 22);
    primary.send_to(&logout_reply, primary_peer).await.expect("send stray logout reply");

    let mut handshake = test_fixture("region_handshake.hex");
    handshake[0] |= 0x40;
    set_sequence(&mut handshake, 23);
    primary.send_to(&handshake, primary_peer).await.expect("send primary handshake");
    receive_message(&primary, |message| matches!(message, Message::RegionHandshakeReply(_))).await;
    let SimulatorMessage { sequence, .. } = next_event(&mut events).await else {
        panic!("expected region handshake event after the stray logout reply");
    };
    assert_eq!(sequence, 23);

    disconnect_signal.send(true).expect("request disconnect");
    drop(events);
    let _result = client.await.expect("session task did not panic");
}

#[test]
fn neighbor_pressure_keeps_primary_live() {
    run_large_stack_test(neighbor_pressure_keeps_primary_live_inner);
}

#[tokio::test]
async fn neighbor_backpressure_keeps_control() {
    let neighbor = UdpSocket::bind("127.0.0.1:0").await.expect("bind neighbor simulator");
    let neighbor_endpoint = neighbor.local_addr().expect("neighbor simulator address");
    let simulator_id = SimulatorId::allocate().expect("allocate neighbor ID");
    let (event_sender, mut event_receiver) = mpsc::channel(1);
    event_sender
        .try_send(SimulatorEvent::Simulator(Event::Failed("hold application events".into()).into()))
        .expect("fill neighbor event channel");
    let (_shutdown_signal, shutdown) = watch::channel(false);
    let (neighbor_requests, _neighbor_request_receiver) = mpsc::channel(32);
    let (_commands, command_receiver) = mpsc::channel(NEIGHBOR_COMMAND_CAPACITY);
    let neighbor_connection = connect_test_neighbor(simulator_id, login_session(neighbor_endpoint), 0x1000_0000_0000_1000)
        .await
        .expect("connect neighbor circuit");
    let packet_memory = SimulatorMemoryBudget::new().for_neighbor();
    let budget = packet_memory.clone();
    let mut task =
        spawn(neighbor_connection.run(event_sender, shutdown, neighbor_requests, command_receiver, mpsc::channel(1).1, packet_memory));

    let (use_circuit, neighbor_peer) = receive(&neighbor).await;
    assert_matches!(Packet::decode(&use_circuit).expect("decode neighbor circuit packet").message(), Message::UseCircuitCode(_));
    neighbor.send_to(&ack(40, 1), neighbor_peer).await.expect("ack neighbor circuit");
    let first_sequence = 41;
    let burst_len = 64;
    let last_sequence = first_sequence + u32::try_from(burst_len).expect("small simulator burst") - 1;
    for sequence in first_sequence..=last_sequence {
        let mut chat = test_fixture("chat_from_simulator.hex");
        chat[0] |= 0x40;
        set_sequence(&mut chat, sequence);
        neighbor.send_to(&chat, neighbor_peer).await.expect("send reliable burst packet");
    }

    neighbor.send_to(&start_ping_packet(last_sequence + 1, 7, 0), neighbor_peer).await.expect("send ping after the consumer pause");

    let mut acknowledged_sequences = HashSet::with_capacity(burst_len);
    let mut answered_ping = false;
    timeout(WAIT, async {
        while !(acknowledged_sequences.len() == burst_len && answered_ping) {
            let (bytes, _) = receive(&neighbor).await;
            let packet = Packet::decode(&bytes).expect("decode neighbor control reply");
            acknowledged_sequences.extend(
                packet.appended_acks().iter().copied().filter(|sequence| (*sequence >= first_sequence) && (*sequence <= last_sequence)),
            );
            if let Message::PacketAck(ack) = packet.message() {
                acknowledged_sequences.extend(
                    ack.packets.iter().map(|item| item.id).filter(|sequence| (*sequence >= first_sequence) && (*sequence <= last_sequence)),
                );
            }
            answered_ping |= matches!(packet.message(), Message::CompletePingCheck(message) if message.ping_id.ping_id == 7);
        }
    })
    .await
    .expect("neighbor ACK and ping handling should continue through a paused-consumer burst");
    assert_eq!(
        acknowledged_sequences,
        (first_sequence..=last_sequence).collect(),
        "every payload retained by the bounded event queue may be acknowledged"
    );
    let retained_bytes = MAX_QUEUED_SIMULATOR_EVENT_BYTES - budget.global_available_bytes();
    assert!(retained_bytes > 0, "accepted packets must remain charged while the consumer is paused");
    assert_eq!(budget.neighbor_available_bytes(), MAX_QUEUED_NEIGHBOR_EVENT_BYTES - retained_bytes);
    assert_eq!(budget.connection_available_bytes(), MAX_NEIGHBOR_CONNECTION_EVENT_BYTES - retained_bytes);
    assert_eq!(budget.decode_slots_available(), 8);

    let mut duplicate_chat = test_fixture("chat_from_simulator.hex");
    duplicate_chat[0] |= 0x40;
    set_sequence(&mut duplicate_chat, first_sequence);
    neighbor.send_to(&duplicate_chat, neighbor_peer).await.expect("retransmit an admitted reliable packet");
    receive_ack(&neighbor, first_sequence).await;

    let mut disable = test_fixture("disable_simulator.hex");
    disable[0] |= 0x40;
    set_sequence(&mut disable, last_sequence + 1);
    neighbor.send_to(&disable, neighbor_peer).await.expect("disable the neighbor after the pressure check");
    receive_ack(&neighbor, last_sequence + 1).await;

    let error = timeout(LOGOUT_TIMEOUT + Duration::from_secs(1), &mut task)
        .await
        .expect("neighbor shutdown should finish after DisableSimulator")
        .expect("neighbor task should not panic");
    assert!(error.is_ok(), "queue pressure must not create a simulator failure");
    assert_eq!(budget.global_available_bytes(), MAX_QUEUED_SIMULATOR_EVENT_BYTES);
    assert_eq!(budget.neighbor_available_bytes(), MAX_QUEUED_NEIGHBOR_EVENT_BYTES);
    assert_eq!(budget.connection_available_bytes(), MAX_NEIGHBOR_CONNECTION_EVENT_BYTES);
    assert_eq!(budget.decode_slots_available(), 8);
    let queued = event_receiver.try_recv().expect("the held event remains queued");
    let SimulatorEvent::Simulator(queued) = queued else {
        panic!("expected queued simulator event");
    };
    assert_matches!(queued.into_event(), Event::Failed(message) if message == "hold application events");
    assert!(
        matches!(event_receiver.try_recv(), Err(TryRecvError::Empty | TryRecvError::Disconnected)),
        "overflow must not deliver queued application updates after failure"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn event_queue_starts_neighbor() {
    let primary = UdpSocket::bind("127.0.0.1:0").await.expect("bind primary simulator");
    let neighbor = UdpSocket::bind("127.0.0.1:0").await.expect("bind neighbor simulator");
    let primary_endpoint = primary.local_addr().expect("primary simulator address");
    let neighbor_endpoint = neighbor.local_addr().expect("neighbor simulator address");
    let (ip, port) = match neighbor_endpoint {
        SocketAddr::V4(endpoint) => (endpoint.ip().octets(), endpoint.port()),
        SocketAddr::V6(_) => panic!("fake neighbor should use IPv4"),
    };
    let agent_id = Uuid::parse_str("ffeeddcc-bbaa-9988-7766-554433221100").expect("agent UUID");
    let neighbor_seed_server = EventQueueTestServer::start(|base| {
        let mut event_url = base.clone();
        event_url.set_path("/neighbor-event-queue");
        vec![
            EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed_response(&event_url))),
            EventServerResponse::Response(response(404, "Not Found", "text/plain", None, "stopped")),
        ]
    });
    let neighbor_seed = neighbor_seed_server.url("/neighbor-seed");
    let server = EventQueueTestServer::start(move |base| {
        let mut event_url = base.clone();
        event_url.set_path("/event-queue");
        let seed = seed_response(&event_url);
        let event = simulator_events(ip, port, agent_id, &neighbor_seed);
        vec![
            EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed)),
            EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &event)),
            hold_response(),
        ]
    });

    let session = AgentSession {
        first_name: "Test".into(),
        last_name: "Resident".into(),
        grid: Grid::Agni,
        message: "Welcome".into(),
        simulator_address: primary_endpoint,
        agent_id,
        session_id: Uuid::parse_str("00112233-4455-6677-8899-aabbccddeeff").expect("session UUID"),
        circuit_code: 0x1122_3344,
        seed_capability: server.url("/seed"),
    };
    let (commands, command_receiver) = mpsc::channel(COMMAND_CAPACITY);
    let (event_sender, received_events) = mpsc::channel(CLIENT_EVENT_CAPACITY + PRIMARY_TERMINAL_EVENT_CAPACITY);
    let mut received_events = EventReceiver::new(received_events);
    let (disconnect, shutdown) = watch::channel(false);
    let worker = spawn(run_session(session, commands.clone(), command_receiver, event_sender, shutdown));

    let (primary_packet, primary_peer) = receive_udp(&primary).await;
    assert_matches!(Packet::decode(&primary_packet).expect("decode initial circuit").message(), Message::UseCircuitCode(_));
    primary.send_to(&acknowledgement(40, 1), primary_peer).await.expect("ack primary circuit");
    let (movement_packet, movement_peer) = receive_udp(&primary).await;
    let movement_packet = Packet::decode(&movement_packet).expect("decode initial movement");
    assert_matches!(movement_packet.message(), Message::CompleteAgentMovement(_));
    primary.send_to(&acknowledgement(41, movement_packet.sequence()), movement_peer).await.expect("ack initial movement");
    let (neighbor_packet, neighbor_peer) = receive_udp(&neighbor).await;
    let neighbor_packet = Packet::decode(&neighbor_packet).expect("decode neighbor circuit");
    assert_eq!(neighbor_packet.sequence(), 1);
    assert!(neighbor_packet.is_reliable());
    assert_matches!(neighbor_packet.message(), Message::UseCircuitCode(_));
    neighbor.send_to(&acknowledgement(40, 1), neighbor_peer).await.expect("ack neighbor circuit");

    let mut saw_event_batch = false;
    let mut saw_capabilities = false;
    while !(saw_event_batch && saw_capabilities) {
        let event = timeout(TEST_TIMEOUT, received_events.recv()).await.expect("forward capability events").expect("network event channel");
        match event {
            Event::CapabilityEventBatch { events, .. } => {
                assert!(!saw_event_batch, "one EventQueue response is published as one application batch");
                assert_eq!(
                    events.iter().map(|event| event.message.as_str()).collect::<Vec<_>>(),
                    ["EnableSimulator", "EstablishAgentCommunication"],
                    "batch items keep simulator wire order"
                );
                saw_event_batch = true;
                assert_matches!(
                    events[1].body.as_map().and_then(|fields| fields.get("seed-capability")),
                    Some(Value::String(seed)) if seed == "[redacted]"
                );
            }
            Event::SimulatorCapabilities { source, .. } if source == neighbor_endpoint => saw_capabilities = true,
            _ => {}
        }
    }
    assert!(request_line(&neighbor_seed_server.next_request()).starts_with("POST /neighbor-seed HTTP/1.1"));

    disconnect.send_replace(true);
    let (logout, _) = receive_udp(&primary).await;
    let logout = Packet::decode(&logout).expect("decode logout");
    assert_matches!(logout.message(), Message::LogoutRequest(_));
    send_logout_reply(&primary, primary_peer, &logout, 41).await;
    timeout(TEST_TIMEOUT, worker).await.expect("network worker shutdown").expect("network task").expect("clean shutdown");
    server.stop();
    let requests = server.finish();
    assert!(requests.len() >= 2, "fake received seed lookup and event poll");
    neighbor_seed_server.stop();
    let _ = neighbor_seed_server.finish();
    assert_ne!(primary_peer, neighbor_peer);
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_cancels_held_poll() {
    let mut server = EventQueueTestServer::start(|base| {
        let mut event_url = base.clone();
        event_url.set_path("/event-queue");
        vec![EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed_response(&event_url))), hold_response()]
    });
    let harness = Box::pin(connected_neighbor_with_seed(server.url("/seed"))).await;
    let seed = timeout(TEST_TIMEOUT, server.next_request_async()).await.expect("primary seed request reaches HTTP worker");
    assert!(request_line(&seed).starts_with("POST /seed HTTP/1.1"));
    let poll = timeout(TEST_TIMEOUT, server.next_request_async()).await.expect("primary EventQueue poll reaches HTTP worker");
    assert!(request_line(&poll).starts_with("POST /event-queue HTTP/1.1"));

    harness.disconnect.send_replace(true);
    let logout = timeout(TEST_TIMEOUT, receive_message(&harness.primary, |message| matches!(message, Message::LogoutRequest(_))))
        .await
        .expect("session sends logout before shutting down its held poll");
    send_logout_reply(&harness.primary, harness.primary_peer, &logout, 24).await;
    timeout(TEST_TIMEOUT, harness.client)
        .await
        .expect("session waits for shutdown workers")
        .expect("session task")
        .expect("clean shutdown");

    assert_eq!(server.finish().len(), 2, "shutdown must close the held poll without starting another request");
}

#[tokio::test(flavor = "multi_thread")]
async fn logout_retransmits_after_drop() {
    let harness = Box::pin(connected_neighbor()).await;

    harness.disconnect.send_replace(true);
    let first = timeout(TEST_TIMEOUT, receive_message(&harness.primary, |message| matches!(message, Message::LogoutRequest(_))))
        .await
        .expect("initial logout request");
    let retry = timeout(LOGOUT_REPLY_TIMEOUT, async {
        let mut buffer = [0u8; 65_535];
        loop {
            let (len, _) = harness.primary.recv_from(&mut buffer).await.expect("receive retransmitted logout");
            let packet = Packet::decode(&buffer[..len]).expect("decode retransmitted packet");
            if matches!(packet.message(), Message::LogoutRequest(_)) {
                break packet;
            }
        }
    })
    .await
    .expect("retransmitted logout request before logout reply timeout");
    assert_eq!(retry.sequence(), first.sequence(), "retransmitted logout keeps the original sequence");
    assert!(retry.is_reliable(), "retransmitted logout stays reliable");
    assert!(retry.is_resent(), "retransmitted logout sets the resent flag");
    send_logout_reply(&harness.primary, harness.primary_peer, &retry, 24).await;
    timeout(TEST_TIMEOUT, harness.client)
        .await
        .expect("session waits for shutdown workers")
        .expect("session task")
        .expect("clean shutdown");
}

#[test]
fn stale_completion_keeps_promoted_primary() {
    run_large_stack_test(run_stale_event_queue_completion_after_capability_replacement_preserves_promoted_primary);
}

async fn run_stale_event_queue_completion_after_capability_replacement_preserves_promoted_primary() {
    let region_handle = 0x1000_0000_0000_1000;
    let agent_id = Uuid::parse_str("ffeeddcc-bbaa-9988-7766-554433221100").expect("agent UUID");
    let mut old_capability_server = EventQueueTestServer::start(|base| {
        let mut event_url = base.clone();
        event_url.set_path("/event-queue");
        vec![EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed_response(&event_url))), hold_response()]
    });
    let mut new_capability_server = EventQueueTestServer::start(|base| {
        let mut event_url = base.clone();
        event_url.set_path("/event-queue");
        vec![EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed_response(&event_url))), hold_response()]
    });
    let old_seed = old_capability_server.url("/old-seed");
    let (release, poll_response) = std_mpsc::channel();
    let mut root_server = EventQueueTestServer::start(move |base| {
        let mut event_url = base.clone();
        event_url.set_path("/event-queue");
        vec![
            EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed_response(&event_url))),
            EventServerResponse::Controlled(poll_response),
            hold_response(),
            hold_response(),
        ]
    });

    let mut harness =
        timeout(TEST_TIMEOUT, connected_neighbor_with_seed(root_server.url("/primary-seed"))).await.expect("connected neighbor setup");
    let neighbor_endpoint = harness.neighbor.local_addr().expect("neighbor endpoint");
    let SocketAddr::V4(neighbor_endpoint_v4) = neighbor_endpoint else { panic!("neighbor endpoint must use IPv4") };
    let request = timeout(TEST_TIMEOUT, root_server.next_request_async()).await.expect("root seed request");
    assert!(request_line(&request).starts_with("POST /primary-seed HTTP/1.1"));
    let request = timeout(TEST_TIMEOUT, root_server.next_request_async()).await.expect("root EventQueue request");
    assert!(request_line(&request).starts_with("POST /event-queue HTTP/1.1"));
    let event = simulator_events(neighbor_endpoint_v4.ip().octets(), neighbor_endpoint_v4.port(), agent_id, &old_seed);
    release.send(response(200, "OK", "application/llsd+xml", None, &event)).expect("release agent communication event");
    timeout(TEST_TIMEOUT, async {
        let mut saw_batch = false;
        let mut saw_capabilities = false;
        while !saw_batch || !saw_capabilities {
            match next_raw_event(&mut harness.events).await {
                Event::CapabilityEventBatch { events, .. } => {
                    saw_batch |= events.iter().any(|event| event.message == "EstablishAgentCommunication");
                }
                Event::SimulatorCapabilities { source, .. } if source == neighbor_endpoint => saw_capabilities = true,
                _ => {}
            }
        }
    })
    .await
    .expect("agent communication event reaches the session and starts neighbor capabilities");
    let request = timeout(TEST_TIMEOUT, old_capability_server.next_request_async()).await.expect("old seed request");
    assert!(request_line(&request).starts_with("POST /old-seed HTTP/1.1"));
    let request = timeout(TEST_TIMEOUT, old_capability_server.next_request_async()).await.expect("old EventQueue poll");
    assert!(request_line(&request).starts_with("POST /event-queue HTTP/1.1"));

    let new_seed = new_capability_server.url("/new-seed");
    let session = login_session(harness.primary.local_addr().expect("primary endpoint"));
    let finish = Packet::new(50, teleport_finish_to(session.agent_id, neighbor_endpoint, region_handle, new_seed.as_str()))
        .with_reliable()
        .encode()
        .expect("encode capability replacement handoff");
    harness.primary.send_to(&finish, harness.primary_peer).await.expect("replace neighbor EventQueue capability");
    receive_ack(&harness.primary, 50).await;
    let request = timeout(TEST_TIMEOUT, new_capability_server.next_request_async()).await.expect("replacement seed request");
    assert!(request_line(&request).starts_with("POST /new-seed HTTP/1.1"));
    let request = timeout(TEST_TIMEOUT, new_capability_server.next_request_async()).await.expect("replacement EventQueue poll");
    assert!(request_line(&request).starts_with("POST /event-queue HTTP/1.1"));
    let mut handshake = test_fixture("region_handshake.hex");
    handshake[0] |= 0x40;
    set_sequence(&mut handshake, 60);
    harness.neighbor.send_to(&handshake, harness.neighbor_peer).await.expect("handshake replacement simulator");
    let reply = timeout(TEST_TIMEOUT, receive_message(&harness.neighbor, |message| matches!(message, Message::RegionHandshakeReply(_))))
        .await
        .expect("replacement handshake reply");
    let movement =
        timeout(TEST_TIMEOUT, receive_message(&harness.neighbor, |message| matches!(message, Message::CompleteAgentMovement(_))))
            .await
            .expect("replacement movement request");
    harness.neighbor.send_to(&ack(61, reply.sequence()), harness.neighbor_peer).await.expect("ack replacement handshake");
    harness.neighbor.send_to(&ack(62, movement.sequence()), harness.neighbor_peer).await.expect("ack replacement movement request");
    harness
        .neighbor
        .send_to(&movement_complete_packet(63, session.agent_id, session.session_id, region_handle), harness.neighbor_peer)
        .await
        .expect("complete movement to replacement simulator");
    timeout(TEST_TIMEOUT, async {
        loop {
            if matches!(next_raw_event(&mut harness.events).await, Event::SimulatorPromoted { simulator_id, .. } if simulator_id == harness.neighbor_id) {
                break;
            }
        }
    })
    .await
    .expect("replacement simulator becomes primary after stale EventQueue completion");

    harness
        .commands
        .send(Command::SendMessage { message: object_request(), delivery: Delivery::Unreliable })
        .await
        .expect("send through replacement primary");
    let (_, route_peer) = timeout(
        TEST_TIMEOUT,
        receive_message_with_peer(&harness.neighbor, |message| matches!(message, Message::RequestMultipleObjects(_))),
    )
    .await
    .expect("request routes through replacement primary");
    assert_eq!(route_peer, harness.neighbor_peer);

    harness.disconnect.send_replace(true);
    let logout = timeout(TEST_TIMEOUT, receive_message(&harness.neighbor, |message| matches!(message, Message::LogoutRequest(_))))
        .await
        .expect("replacement primary receives shutdown logout");
    send_logout_reply(&harness.neighbor, harness.neighbor_peer, &logout, 64).await;
    timeout(TEST_TIMEOUT, harness.client).await.expect("session shutdown").expect("session task").expect("clean shutdown");
    assert_eq!(old_capability_server.finish().len(), 2, "replacement cancels the old held poll");
    assert!(new_capability_server.finish().len() >= 2, "replacement EventQueue worker sent seed and poll requests");
    root_server.stop();
    assert!(root_server.finish().len() >= 2, "root EventQueue worker sent its seed and event requests");
}

#[tokio::test(flavor = "multi_thread")]
async fn crossed_region_awaits_movement() {
    let primary = UdpSocket::bind("127.0.0.1:0").await.expect("bind primary simulator");
    let neighbor = UdpSocket::bind("127.0.0.1:0").await.expect("bind destination simulator");
    let primary_endpoint = primary.local_addr().expect("primary simulator address");
    let neighbor_endpoint = neighbor.local_addr().expect("destination simulator address");
    let SocketAddr::V4(neighbor_endpoint_v4) = neighbor_endpoint else { panic!("fake destination must use IPv4") };
    let agent_id = Uuid::parse_str("ffeeddcc-bbaa-9988-7766-554433221100").expect("agent UUID");
    let session_id = Uuid::parse_str("00112233-4455-6677-8899-aabbccddeeff").expect("session UUID");
    let region_handle = 0x1000_0000_0000_1000;
    let neighbor_seed_server = EventQueueTestServer::start(|base| {
        let mut event_url = base.clone();
        event_url.set_path("/neighbor-event-queue");
        vec![EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed_response(&event_url))), hold_response()]
    });
    let neighbor_seed = neighbor_seed_server.url("/neighbor-seed");
    let primary_seed_server = EventQueueTestServer::start(move |base| {
        let mut event_url = base.clone();
        event_url.set_path("/primary-event-queue");
        vec![
            EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed_response(&event_url))),
            EventServerResponse::Response(response(
                200,
                "OK",
                "application/llsd+xml",
                None,
                &crossed_region_events(agent_id, session_id, region_handle, neighbor_endpoint_v4, &neighbor_seed),
            )),
            hold_response(),
        ]
    });
    let session = AgentSession {
        first_name: "Test".into(),
        last_name: "Resident".into(),
        grid: Grid::Agni,
        message: "Welcome".into(),
        simulator_address: primary_endpoint,
        agent_id,
        session_id,
        circuit_code: 0x1122_3344,
        seed_capability: primary_seed_server.url("/primary-seed"),
    };
    let (commands, command_receiver) = mpsc::channel(COMMAND_CAPACITY);
    let (event_sender, received_events) = mpsc::channel(CLIENT_EVENT_CAPACITY + PRIMARY_TERMINAL_EVENT_CAPACITY);
    let mut received_events = EventReceiver::new(received_events);
    let (_disconnect, shutdown) = watch::channel(false);
    let worker = spawn(run_session(session.clone(), commands.clone(), command_receiver, event_sender, shutdown));

    let (primary_packet, primary_peer) = receive_udp(&primary).await;
    assert_matches!(Packet::decode(&primary_packet).expect("decode primary circuit").message(), Message::UseCircuitCode(_));
    primary.send_to(&acknowledgement(40, 1), primary_peer).await.expect("ack primary circuit");
    let (movement, movement_peer) = receive_udp(&primary).await;
    let movement = Packet::decode(&movement).expect("decode primary movement request");
    assert_matches!(movement.message(), Message::CompleteAgentMovement(_));
    primary.send_to(&acknowledgement(41, movement.sequence()), movement_peer).await.expect("ack primary movement request");

    let mut primary_handshake = test_fixture("region_handshake.hex");
    primary_handshake[0] |= 0x40;
    set_sequence(&mut primary_handshake, 22);
    primary.send_to(&primary_handshake, primary_peer).await.expect("send primary region handshake");
    let reply = receive_message(&primary, |message| matches!(message, Message::RegionHandshakeReply(_))).await;
    primary.send_to(&acknowledgement(42, reply.sequence()), primary_peer).await.expect("ack primary handshake reply");
    let mut primary_movement_complete = test_fixture("agent_movement_complete.hex");
    primary_movement_complete[0] |= 0x40;
    set_sequence(&mut primary_movement_complete, 23);
    primary.send_to(&primary_movement_complete, primary_peer).await.expect("complete primary movement");

    let primary_id = loop {
        match timeout(TEST_TIMEOUT, received_events.recv()).await.expect("receive primary events").expect("event channel remains open") {
            Event::SimulatorConnected { simulator_id, endpoint, region_handle: None } if endpoint == primary_endpoint => {
                break simulator_id;
            }
            _ => {}
        }
    };
    let (neighbor_id, neighbor_peer) =
        prepare_crossed_region_destination(&neighbor, neighbor_endpoint, region_handle, &session, &mut received_events).await;
    promote_crossed_region(&neighbor, neighbor_peer, region_handle, &session, primary_id, neighbor_id, &mut received_events).await;

    commands
        .send(Command::SendMessage {
            message: Message::CompletePingCheck(CompletePingCheck { ping_id: PingId { ping_id: 9 } }),
            delivery: Delivery::Unreliable,
        })
        .await
        .expect("send through the promoted simulator");
    let routed = receive_message(&neighbor, |message| matches!(message, Message::CompletePingCheck(_))).await;
    assert_matches!(routed.message(), Message::CompletePingCheck(_));

    drop(commands);
    let logout = receive_message(&neighbor, |message| matches!(message, Message::LogoutRequest(_))).await;
    assert_matches!(logout.message(), Message::LogoutRequest(_));
    send_logout_reply(&neighbor, neighbor_peer, &logout, 47).await;
    timeout(TEST_TIMEOUT, worker).await.expect("network worker shutdown").expect("network task").expect("clean shutdown");
    primary_seed_server.stop();
    let primary_requests = primary_seed_server.finish();
    assert!(primary_requests.len() >= 2, "primary event queue should receive its seed and poll requests");
    neighbor_seed_server.stop();
    let _ = neighbor_seed_server.finish();
}

fn establish_agent_communication_event(id: i32, ip: [u8; 4], port: u16, agent_id: Uuid, seed: &Url) -> String {
    let establish = Value::Map(Map::from([
        ("message".to_owned(), Value::String("EstablishAgentCommunication".to_owned())),
        (
            "body".to_owned(),
            Value::Map(Map::from([
                ("agent-id".to_owned(), Value::Uuid(agent_id)),
                (
                    "sim-ip-and-port".to_owned(),
                    Value::String(format!("{}:{}", ip.iter().map(u8::to_string).collect::<Vec<_>>().join("."), port)),
                ),
                ("seed-capability".to_owned(), Value::String(seed.to_string())),
            ])),
        ),
    ]));
    let batch = Value::Map(Map::from([("id".to_owned(), Value::Integer(id)), ("events".to_owned(), Value::Array(vec![establish]))]));
    xml::to_string(&batch).expect("encode EstablishAgentCommunication event batch")
}

#[tokio::test(flavor = "multi_thread")]
async fn neighbor_capabilities_restart_after_seed_failure() {
    let primary = UdpSocket::bind("127.0.0.1:0").await.expect("bind primary simulator");
    let neighbor = UdpSocket::bind("127.0.0.1:0").await.expect("bind neighbor simulator");
    let primary_endpoint = primary.local_addr().expect("primary simulator address");
    let neighbor_endpoint = neighbor.local_addr().expect("neighbor simulator address");
    let neighbor_ip = match neighbor_endpoint {
        SocketAddr::V4(address) => address.ip().octets(),
        SocketAddr::V6(_) => unreachable!("bound IPv4 loopback"),
    };
    let agent_id = Uuid::parse_str(AGENT_ID).expect("valid agent UUID");

    let mut neighbor_seed_server = EventQueueTestServer::start(|base| {
        let mut event_url = base.clone();
        event_url.set_path("/neighbor-event-queue");
        vec![
            EventServerResponse::Response(response(404, "Not Found", "text/plain", None, "missing seed")),
            EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed_response(&event_url))),
            hold_response(),
        ]
    });
    let neighbor_seed_bad = neighbor_seed_server.url("/neighbor-seed-bad");
    let neighbor_seed_good = neighbor_seed_server.url("/neighbor-seed-good");
    let (second_poll_tx, second_poll_rx) = std_mpsc::channel();
    let primary_server = EventQueueTestServer::start(move |base| {
        let mut event_url = base.clone();
        event_url.set_path("/event-queue");
        let events = simulator_events(neighbor_ip, neighbor_endpoint.port(), agent_id, &neighbor_seed_bad);
        vec![
            EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed_response(&event_url))),
            EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &events)),
            EventServerResponse::Controlled(second_poll_rx),
            hold_response(),
        ]
    });

    let session = AgentSession {
        first_name: "Test".into(),
        last_name: "Resident".into(),
        grid: Grid::Agni,
        message: "Welcome".into(),
        agent_id,
        session_id: Uuid::parse_str(SESSION_ID).expect("valid session UUID"),
        circuit_code: CIRCUIT_CODE,
        simulator_address: primary_endpoint,
        seed_capability: primary_server.url("/seed"),
    };
    let (commands, command_receiver) = mpsc::channel(COMMAND_CAPACITY);
    let (event_sender, received_events) = mpsc::channel(CLIENT_EVENT_CAPACITY + PRIMARY_TERMINAL_EVENT_CAPACITY);
    let mut received_events = EventReceiver::new(received_events);
    let (disconnect, shutdown) = watch::channel(false);
    let worker = spawn(run_session(session, commands.clone(), command_receiver, event_sender, shutdown));

    let (primary_packet, primary_peer) = receive_udp(&primary).await;
    assert_matches!(Packet::decode(&primary_packet).expect("decode primary circuit").message(), Message::UseCircuitCode(_));
    primary.send_to(&acknowledgement(40, 1), primary_peer).await.expect("ack primary circuit");
    let (movement, movement_peer) = receive_udp(&primary).await;
    let movement = Packet::decode(&movement).expect("decode primary movement request");
    assert_matches!(movement.message(), Message::CompleteAgentMovement(_));
    primary.send_to(&acknowledgement(41, movement.sequence()), movement_peer).await.expect("ack primary movement request");

    let (neighbor_packet, neighbor_peer) = receive_udp(&neighbor).await;
    let neighbor_packet = Packet::decode(&neighbor_packet).expect("decode neighbor circuit");
    assert_matches!(neighbor_packet.message(), Message::UseCircuitCode(_));
    neighbor.send_to(&acknowledgement(40, neighbor_packet.sequence()), neighbor_peer).await.expect("ack neighbor circuit");

    let mut saw_initial_capabilities = false;
    let mut saw_capability_error = false;
    while !(saw_initial_capabilities && saw_capability_error) {
        match timeout(TEST_TIMEOUT, received_events.recv()).await.expect("receive neighbor capability failure").expect("event channel open")
        {
            Event::SimulatorCapabilities { source, .. } if source == neighbor_endpoint => saw_initial_capabilities = true,
            Event::CapabilityError { source, capability, .. } if source == neighbor_endpoint && capability == "EventQueueGet" => {
                saw_capability_error = true;
            }
            _ => {}
        }
    }
    let bad_seed_request = timeout(TEST_TIMEOUT, neighbor_seed_server.next_request_async()).await.expect("first neighbor seed request");
    assert!(request_line(&bad_seed_request).starts_with("POST /neighbor-seed-bad HTTP/1.1"));

    let retry_batch = establish_agent_communication_event(2, neighbor_ip, neighbor_endpoint.port(), agent_id, &neighbor_seed_good);
    second_poll_tx.send(response(200, "OK", "application/llsd+xml", None, &retry_batch)).expect("send second EstablishAgentCommunication");

    let restarted_capabilities = timeout(TEST_TIMEOUT, async {
        loop {
            match received_events.recv().await.expect("event channel open") {
                Event::SimulatorCapabilities { source, capabilities, .. } if source == neighbor_endpoint => break capabilities,
                _ => {}
            }
        }
    })
    .await
    .expect("second EstablishAgentCommunication should restart neighbor capabilities");

    let good_seed_request = timeout(TEST_TIMEOUT, neighbor_seed_server.next_request_async()).await.expect("second neighbor seed request");
    assert!(request_line(&good_seed_request).starts_with("POST /neighbor-seed-good HTTP/1.1"));
    let poll_request = timeout(TEST_TIMEOUT, neighbor_seed_server.next_request_async()).await.expect("neighbor event queue poll");
    assert!(request_line(&poll_request).starts_with("POST /neighbor-event-queue HTTP/1.1"));
    drop(restarted_capabilities);

    disconnect.send_replace(true);
    let logout = receive_message(&primary, |message| matches!(message, Message::LogoutRequest(_))).await;
    send_logout_reply(&primary, primary_peer, &logout, 42).await;
    timeout(TEST_TIMEOUT, worker).await.expect("network worker shutdown").expect("network task").expect("clean shutdown");
    primary_server.stop();
    let _ = primary_server.finish();
    neighbor_seed_server.stop();
    let _ = neighbor_seed_server.finish();
}

#[tokio::test(start_paused = true)]
async fn neighbor_connects_after_connect_failure() {
    let mut harness = Box::pin(connected_neighbor()).await;
    let second_neighbor = UdpSocket::bind("127.0.0.1:0").await.expect("bind second neighbor simulator");
    let second_endpoint = second_neighbor.local_addr().expect("second neighbor simulator address");
    let second_region = 0x2000_0000_0000_2000;

    announce_neighbor(&harness.primary, harness.primary_peer, second_endpoint, second_region, 31).await;
    let (use_circuit, _first_peer) = receive(&second_neighbor).await;
    let use_circuit = Packet::decode(&use_circuit).expect("decode first UseCircuitCode");
    assert_matches!(use_circuit.message(), Message::UseCircuitCode(_));

    let mut primary_buf = [0; 65_535];
    let mut primary_reply_seq = 100u32;
    let failed_id = timeout(KEEPALIVE_TIMEOUT * 4, async {
        loop {
            tokio::select! {
                event = next_raw_event(&mut harness.events) => {
                    match event {
                        Event::SimulatorConnectFailed { simulator_id, region_handle, endpoint }
                        | Event::SimulatorFailed { simulator_id, region_handle: Some(region_handle), endpoint, .. }
                            if region_handle == second_region && endpoint == second_endpoint =>
                        {
                            break simulator_id;
                        }
                        _ => {}
                    }
                }
                received = harness.primary.recv_from(&mut primary_buf) => {
                    let (len, peer) = received.expect("receive primary keepalive");
                    if let Ok(packet) = Packet::decode(&primary_buf[..len]) {
                        if packet.is_reliable() {
                            primary_reply_seq += 1;
                            harness
                                .primary
                                .send_to(&ack(primary_reply_seq, packet.sequence()), peer)
                                .await
                                .expect("ack reliable primary packet");
                        }
                        if let Message::StartPingCheck(ping) = packet.message() {
                            primary_reply_seq += 1;
                            let reply = Packet::new(
                                primary_reply_seq,
                                Message::CompletePingCheck(CompletePingCheck { ping_id: PingId { ping_id: ping.ping_id.ping_id } }),
                            )
                            .encode()
                            .expect("encode CompletePingCheck");
                            harness.primary.send_to(&reply, peer).await.expect("send CompletePingCheck");
                        }
                    }
                }
            }
        }
    })
    .await
    .expect("unanswered UseCircuitCode should fail neighbor connect");

    while second_neighbor.try_recv_from(&mut primary_buf).is_ok() {}
    announce_neighbor(&harness.primary, harness.primary_peer, second_endpoint, second_region, 32).await;
    let (retry_packet, retry_peer) = receive(&second_neighbor).await;
    let retry_packet = Packet::decode(&retry_packet).expect("decode retry UseCircuitCode");
    assert_matches!(retry_packet.message(), Message::UseCircuitCode(_));
    second_neighbor.send_to(&ack(40, retry_packet.sequence()), retry_peer).await.expect("ack retry UseCircuitCode");

    let connected_id = timeout(WAIT, async {
        loop {
            match next_raw_event(&mut harness.events).await {
                Event::SimulatorConnected { simulator_id, region_handle: Some(region), endpoint }
                    if region == second_region && endpoint == second_endpoint =>
                {
                    break simulator_id;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("second EnableSimulator should connect after connect failure");
    assert_ne!(connected_id, failed_id);

    harness.shutdown().await;
}

fn reversed_simulator_events(ip: [u8; 4], port: u16, agent_id: Uuid, seed: &Url) -> String {
    let simulator = Value::Map(Map::from([
        ("Handle".to_owned(), Value::Binary(0x1000_0000_0000_1000_u64.to_be_bytes().to_vec().into())),
        ("IP".to_owned(), Value::Binary(ip.to_vec().into())),
        ("Port".to_owned(), Value::Integer(i32::from(port))),
    ]));
    let enable = Value::Map(Map::from([
        ("message".to_owned(), Value::String("EnableSimulator".to_owned())),
        ("body".to_owned(), Value::Map(Map::from([("SimulatorInfo".to_owned(), Value::Array(vec![simulator]))]))),
    ]));
    let establish = Value::Map(Map::from([
        ("message".to_owned(), Value::String("EstablishAgentCommunication".to_owned())),
        (
            "body".to_owned(),
            Value::Map(Map::from([
                ("agent-id".to_owned(), Value::Uuid(agent_id)),
                (
                    "sim-ip-and-port".to_owned(),
                    Value::String(format!("{}:{}", ip.iter().map(u8::to_string).collect::<Vec<_>>().join("."), port)),
                ),
                ("seed-capability".to_owned(), Value::String(seed.to_string())),
            ])),
        ),
    ]));
    let batch = Value::Map(Map::from([("id".to_owned(), Value::Integer(1)), ("events".to_owned(), Value::Array(vec![establish, enable]))]));
    xml::to_string(&batch).expect("encode reversed LLSD event queue response")
}

#[tokio::test(flavor = "multi_thread")]
async fn establish_agent_communication_before_enable_simulator() {
    let primary = UdpSocket::bind("127.0.0.1:0").await.expect("bind primary simulator");
    let neighbor = UdpSocket::bind("127.0.0.1:0").await.expect("bind neighbor simulator");
    let primary_endpoint = primary.local_addr().expect("primary simulator address");
    let neighbor_endpoint = neighbor.local_addr().expect("neighbor simulator address");
    let neighbor_ip = match neighbor_endpoint {
        SocketAddr::V4(address) => address.ip().octets(),
        SocketAddr::V6(_) => unreachable!("bound IPv4 loopback"),
    };
    let agent_id = Uuid::parse_str(AGENT_ID).expect("valid agent UUID");

    let mut neighbor_seed_server = EventQueueTestServer::start(|base| {
        let mut event_url = base.clone();
        event_url.set_path("/neighbor-event-queue");
        vec![EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed_response(&event_url))), hold_response()]
    });
    let neighbor_seed = neighbor_seed_server.url("/neighbor-seed");
    let primary_server = EventQueueTestServer::start(move |base| {
        let mut event_url = base.clone();
        event_url.set_path("/event-queue");
        let events = reversed_simulator_events(neighbor_ip, neighbor_endpoint.port(), agent_id, &neighbor_seed);
        vec![
            EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &seed_response(&event_url))),
            EventServerResponse::Response(response(200, "OK", "application/llsd+xml", None, &events)),
            hold_response(),
        ]
    });

    let session = AgentSession {
        first_name: "Test".into(),
        last_name: "Resident".into(),
        grid: Grid::Agni,
        message: "Welcome".into(),
        agent_id,
        session_id: Uuid::parse_str(SESSION_ID).expect("valid session UUID"),
        circuit_code: CIRCUIT_CODE,
        simulator_address: primary_endpoint,
        seed_capability: primary_server.url("/seed"),
    };
    let (commands, command_receiver) = mpsc::channel(COMMAND_CAPACITY);
    let (event_sender, received_events) = mpsc::channel(CLIENT_EVENT_CAPACITY + PRIMARY_TERMINAL_EVENT_CAPACITY);
    let mut received_events = EventReceiver::new(received_events);
    let (disconnect, shutdown) = watch::channel(false);
    let worker = spawn(run_session(session, commands.clone(), command_receiver, event_sender, shutdown));

    let (primary_packet, primary_peer) = receive_udp(&primary).await;
    assert_matches!(Packet::decode(&primary_packet).expect("decode primary circuit").message(), Message::UseCircuitCode(_));
    primary.send_to(&acknowledgement(40, 1), primary_peer).await.expect("ack primary circuit");
    let (movement, movement_peer) = receive_udp(&primary).await;
    let movement = Packet::decode(&movement).expect("decode primary movement request");
    assert_matches!(movement.message(), Message::CompleteAgentMovement(_));
    primary.send_to(&acknowledgement(41, movement.sequence()), movement_peer).await.expect("ack primary movement request");

    let (neighbor_packet, neighbor_peer) = receive_udp(&neighbor).await;
    let neighbor_packet = Packet::decode(&neighbor_packet).expect("decode neighbor circuit");
    assert_matches!(neighbor_packet.message(), Message::UseCircuitCode(_));
    neighbor.send_to(&acknowledgement(40, neighbor_packet.sequence()), neighbor_peer).await.expect("ack neighbor circuit");

    timeout(TEST_TIMEOUT, async {
        loop {
            match received_events.recv().await.expect("event channel open") {
                Event::SimulatorCapabilities { source, .. } if source == neighbor_endpoint => break,
                _ => {}
            }
        }
    })
    .await
    .expect("EstablishAgentCommunication before EnableSimulator should start neighbor capabilities");

    let seed_request = timeout(TEST_TIMEOUT, neighbor_seed_server.next_request_async()).await.expect("neighbor seed request");
    assert!(request_line(&seed_request).starts_with("POST /neighbor-seed HTTP/1.1"));
    let poll_request = timeout(TEST_TIMEOUT, neighbor_seed_server.next_request_async()).await.expect("neighbor event queue poll");
    assert!(request_line(&poll_request).starts_with("POST /neighbor-event-queue HTTP/1.1"));

    disconnect.send_replace(true);
    let logout = receive_message(&primary, |message| matches!(message, Message::LogoutRequest(_))).await;
    send_logout_reply(&primary, primary_peer, &logout, 42).await;
    timeout(TEST_TIMEOUT, worker).await.expect("network worker shutdown").expect("network task").expect("clean shutdown");
    primary_server.stop();
    let _ = primary_server.finish();
    neighbor_seed_server.stop();
    let _ = neighbor_seed_server.finish();
}
