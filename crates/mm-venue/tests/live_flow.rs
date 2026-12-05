//! Agent-driving and end-to-end socket tests for the venue adapter.

mod support;

use std::time::{Duration, Instant};

use mm_core::Agent;
use mm_core::domain::{Nanos, Position};
use mm_venue::{JsonCodec, run, step, timer};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{self, Message};

fn value(frame: &[u8]) -> Value {
    serde_json::from_slice(frame).expect("outbound frame is JSON")
}

#[test]
fn step_quotes_both_sides_then_tracks_a_fill_and_stale_cancels() {
    let mut codec = JsonCodec::new();
    let mut agent = Agent::new(support::config());

    // One book is enough: warm-up is zero in the test config.
    let book = support::book_json(1, 1_000);
    let frames = step(&mut codec, &mut agent, book.as_bytes(), Nanos(1_000)).expect("book step");
    let places: Vec<Value> = frames
        .iter()
        .map(|frame| value(frame))
        .filter(|frame| frame["type"] == "place")
        .collect();
    assert_eq!(places.len(), 2, "one post-only place per side");

    let bid = places
        .iter()
        .find(|frame| frame["side"] == "buy")
        .expect("a bid place");
    assert_eq!(bid["px"], json!(997));
    assert_eq!(bid["qty"], json!(2));
    assert_eq!(bid["post_only"], json!(true));
    let bid_id = bid["id"].as_u64().expect("bid id");

    let ask = places
        .iter()
        .find(|frame| frame["side"] == "sell")
        .expect("an ask place");
    assert_eq!(ask["px"], json!(1003));
    assert_eq!(ask["post_only"], json!(true));

    // Acknowledge the bid, then fill one lot of it.
    let ack = format!(r#"{{"type":"ack","seq":2,"ts_ns":1000,"id":{bid_id}}}"#);
    step(&mut codec, &mut agent, ack.as_bytes(), Nanos(1_000)).expect("ack step");
    let fill = format!(
        r#"{{"type":"fill","seq":3,"ts_ns":1000,"id":{bid_id},"side":"buy","px":997,"qty":1}}"#
    );
    step(&mut codec, &mut agent, fill.as_bytes(), Nanos(1_000)).expect("fill step");
    assert_eq!(agent.oms().position(), Position(1));

    // No book for > stale_after: the agent pulls every resting order.
    let stale = Nanos(1_000 + 2_000_000);
    let cancels = timer(&mut codec, &mut agent, stale);
    assert_eq!(cancels.len(), 2, "both working orders are cancelled");
    for frame in &cancels {
        assert_eq!(value(frame)["type"], json!("cancel"));
    }
}

fn serve(listener: std::net::TcpListener) -> bool {
    let (stream, _peer) = listener.accept().expect("accept client");
    stream.set_nodelay(true).expect("nodelay");
    let mut socket = tungstenite::accept(stream).expect("server handshake");
    socket
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(50)))
        .expect("read timeout");

    for seq in 1..=5u64 {
        let frame = support::book_json(seq, seq * 1_000);
        socket
            .send(Message::Text(frame.into()))
            .expect("send book frame");
    }

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_place = false;
    while Instant::now() < deadline && !saw_place {
        match socket.read() {
            Ok(Message::Text(text)) => saw_place = text.as_str().contains("\"place\""),
            Ok(Message::Binary(bytes)) => {
                saw_place = String::from_utf8_lossy(&bytes).contains("\"place\"");
            }
            Ok(Message::Ping(payload)) => {
                let _ = socket.send(Message::Pong(payload));
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }

    let _ = socket.close(None);
    saw_place
}

#[tokio::test(flavor = "current_thread")]
async fn run_reads_books_and_sends_places_over_a_socket() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local address");
    let server = std::thread::spawn(move || serve(listener));

    let url = format!("ws://{addr}/");
    let summary = tokio::time::timeout(
        Duration::from_secs(10),
        run(&url, JsonCodec::new(), Agent::new(support::config())),
    )
    .await
    .expect("run completed before the timeout")
    .expect("run returned Ok");

    let saw_place = server.join().expect("server thread joined");
    assert!(saw_place, "server never saw a place frame");
    assert!(summary.frames_in >= 5, "every book frame was counted");
    assert!(summary.frames_out > 0, "places and resync frames were sent");
}
