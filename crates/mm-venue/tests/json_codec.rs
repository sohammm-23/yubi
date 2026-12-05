//! Codec round-trip tests against hand-written JSON frames.

mod support;

use std::num::NonZeroU32;

use mm_core::config::RiskConfig;
use mm_core::domain::{
    BookView, Command, Event, Level, Nanos, OrderId, Px, Qty, RejectReason, Side, TapeTrade,
};
use mm_core::risk::{RiskContext, RiskGate};
use mm_core::{Agent, Exposure};
use mm_venue::{Codec, CodecError, JsonCodec, step};
use serde_json::{Value, json};

fn qty(value: u32) -> Qty {
    NonZeroU32::new(value).expect("non-zero quantity")
}

/// A 4-lot bid at 99 and a 6-lot ask at 101.
fn book_event() -> Event {
    Event::Book {
        at: Nanos(1_000),
        view: BookView {
            bid: Some(Level { px: Px(99), qty: 4 }),
            ask: Some(Level {
                px: Px(101),
                qty: 6,
            }),
        },
    }
}

#[test]
fn decodes_every_inbound_frame_type() {
    let mut codec = JsonCodec::new();
    let mut events = Vec::new();

    codec
        .decode(
            br#"{"type":"book","seq":1,"ts_ns":1000,"bid_px":99,"bid_qty":4,"ask_px":101,"ask_qty":6}"#,
            &mut events,
        )
        .expect("book frame");
    assert_eq!(events.remove(0), book_event());

    codec
        .decode(
            br#"{"type":"trade","seq":2,"ts_ns":1001,"px":100,"qty":3,"aggressor":"buy"}"#,
            &mut events,
        )
        .expect("buyer-initiated trade");
    assert_eq!(
        events.remove(0),
        Event::Trade {
            at: Nanos(1_001),
            trade: TapeTrade {
                px: Px(100),
                qty: qty(3),
                aggressor: Side::Bid,
            },
        }
    );

    codec
        .decode(
            br#"{"type":"trade","seq":3,"ts_ns":1002,"px":100,"qty":2,"aggressor":"sell"}"#,
            &mut events,
        )
        .expect("seller-initiated trade");
    assert_eq!(
        events.remove(0),
        Event::Trade {
            at: Nanos(1_002),
            trade: TapeTrade {
                px: Px(100),
                qty: qty(2),
                aggressor: Side::Ask,
            },
        }
    );

    codec
        .decode(
            br#"{"type":"ack","seq":4,"ts_ns":1003,"id":7}"#,
            &mut events,
        )
        .expect("ack frame");
    assert_eq!(
        events.remove(0),
        Event::Ack {
            at: Nanos(1_003),
            id: OrderId(7),
        }
    );

    codec
        .decode(
            br#"{"type":"fill","seq":5,"ts_ns":1004,"id":7,"side":"sell","px":101,"qty":2}"#,
            &mut events,
        )
        .expect("fill frame");
    assert_eq!(
        events.remove(0),
        Event::Fill {
            at: Nanos(1_004),
            id: OrderId(7),
            side: Side::Ask,
            px: Px(101),
            qty: qty(2),
        }
    );

    codec
        .decode(
            br#"{"type":"cancel_ack","seq":6,"ts_ns":1005,"id":7}"#,
            &mut events,
        )
        .expect("cancel_ack frame");
    assert_eq!(
        events.remove(0),
        Event::CancelAck {
            at: Nanos(1_005),
            id: OrderId(7),
        }
    );

    let reasons = [
        ("post_only_would_cross", RejectReason::PostOnlyWouldCross),
        ("too_late_to_cancel", RejectReason::TooLateToCancel),
        ("unknown_order", RejectReason::UnknownOrder),
        ("other", RejectReason::Other),
    ];
    for (index, (word, reason)) in reasons.iter().enumerate() {
        let seq = 7 + index as u64;
        let frame =
            format!(r#"{{"type":"reject","seq":{seq},"ts_ns":1006,"id":7,"reason":"{word}"}}"#);
        codec
            .decode(frame.as_bytes(), &mut events)
            .expect("reject frame");
        assert_eq!(
            events.remove(0),
            Event::Reject {
                at: Nanos(1_006),
                id: OrderId(7),
                reason: *reason,
            }
        );
    }

    assert!(events.is_empty());
}

#[test]
fn decodes_a_one_sided_book() {
    let mut codec = JsonCodec::new();
    let mut events = Vec::new();
    codec
        .decode(
            br#"{"type":"book","seq":42,"ts_ns":10,"bid_px":99,"bid_qty":4}"#,
            &mut events,
        )
        .expect("one-sided book");
    assert_eq!(
        events.remove(0),
        Event::Book {
            at: Nanos(10),
            view: BookView {
                bid: Some(Level { px: Px(99), qty: 4 }),
                ask: None,
            },
        }
    );
}

#[test]
fn rejects_a_zero_quantity_somewhere_in_the_frame() {
    let mut codec = JsonCodec::new();
    let mut events = Vec::new();
    let error = codec
        .decode(
            br#"{"type":"trade","seq":1,"ts_ns":10,"px":100,"qty":0,"aggressor":"buy"}"#,
            &mut events,
        )
        .expect_err("zero quantity is malformed");
    assert!(matches!(error, CodecError::Malformed(_)));
    assert!(events.is_empty());
}

fn risk_config() -> RiskConfig {
    RiskConfig {
        max_position: 20,
        max_order_qty: 5,
        max_open_orders: 4,
        price_band_sigmas: 8.0,
        min_band_ticks: 25,
        max_msgs_per_sec: 1000,
        stale_after_ns: 1_000_000,
        max_drawdown: 5000,
        max_band_ticks: i64::MAX / 4,
    }
}

fn risk_context() -> RiskContext {
    RiskContext {
        now: Nanos(1),
        exposure: Exposure {
            position: 0,
            open_buy: 0,
            open_sell: 0,
            worst_long: 0,
            worst_short: 0,
            open_orders: 0,
        },
        fair: 100.0,
        sigma: 1.0,
        best_bid: Some(Px(99)),
        best_ask: Some(Px(101)),
        own_bid: None,
        own_ask: None,
        last_book_at: Some(Nanos(1)),
        equity: 0,
        has_violation: false,
    }
}

/// Obtain a real `Approved` through the risk gate, the only constructor.
fn approved(command: Command) -> mm_core::Approved {
    let mut gate = RiskGate::new(&risk_config());
    let mut out = Vec::new();
    gate.check(&[command], &risk_context(), &mut out);
    assert_eq!(out.len(), 1, "the risk gate should pass this command");
    out.remove(0)
}

#[test]
fn encodes_place_and_cancel_frames() {
    let mut codec = JsonCodec::new();

    let place = approved(Command::Place {
        id: OrderId(7),
        side: Side::Bid,
        px: Px(99),
        qty: qty(3),
        post_only: true,
    });
    let encoded: Value = serde_json::from_slice(&codec.encode(&place)).expect("place json");
    assert_eq!(
        encoded,
        json!({"type":"place","id":7,"side":"buy","px":99,"qty":3,"post_only":true})
    );

    let cancel = approved(Command::Cancel { id: OrderId(9) });
    let encoded: Value = serde_json::from_slice(&codec.encode(&cancel)).expect("cancel json");
    assert_eq!(encoded, json!({"type":"cancel","id":9}));
}

#[test]
fn a_sequence_gap_is_an_error_then_step_resyncs() {
    let mut codec = JsonCodec::new();
    let mut events = Vec::new();

    codec
        .decode(support::book_json(1, 1_000).as_bytes(), &mut events)
        .expect("first frame");
    assert_eq!(codec.last_seq(), Some(1));

    let error = codec
        .decode(support::book_json(3, 2_000).as_bytes(), &mut events)
        .expect_err("seq 2 is missing");
    match error {
        CodecError::SequenceGap { expected, got } => {
            assert_eq!(expected, 2);
            assert_eq!(got, 3);
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // `step` catches the gap and returns the resync frames.
    let mut agent = Agent::new(support::config());
    let frames = step(
        &mut codec,
        &mut agent,
        support::book_json(3, 2_000).as_bytes(),
        Nanos(3_000),
    )
    .expect("gap is recoverable");
    let mut values: Vec<Value> = frames
        .iter()
        .map(|frame| serde_json::from_slice(frame).expect("resync json"))
        .collect();
    assert_eq!(values.len(), 2);
    assert!(values.contains(&json!({"type":"cancel_all"})));
    assert!(values.contains(&json!({"type":"snapshot_request"})));

    // Resync clears the expected sequence, so the retried frame is accepted.
    values.clear();
    events.clear();
    codec
        .decode(support::book_json(3, 2_000).as_bytes(), &mut events)
        .expect("sequence restarts after resync");
    assert_eq!(codec.last_seq(), Some(3));
    assert_eq!(events.len(), 1);
}
