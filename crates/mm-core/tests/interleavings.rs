//! Explicit-state interleaving checker for the agent (spec claim 1, section 11).
//!
//! The model, the exhaustive search, and every invariant now live in
//! [`mm_core::checker`] so the `mm demo` binary can run them too. This test
//! calls [`mm_core::checker::explore`], prints the summary line, and keeps the
//! named races as regression tests driven through
//! [`mm_core::checker::Harness`]. The scope decisions and mutation checks are
//! documented on the checker module itself.

#![allow(clippy::unwrap_used)]

use mm_core::checker::{CheckConfig, Counterexample, Harness, explore};
use mm_core::oms::{OrderState, Terminal};
use mm_core::{Event, RejectReason};

/// Render a counterexample path one event per line.
fn format_path(path: &[Event]) -> String {
    if path.is_empty() {
        "<warm-up only>".to_string()
    } else {
        path.iter()
            .enumerate()
            .map(|(i, e)| format!("  [{i}] {e:?}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn report_failure(cx: &Counterexample) -> ! {
    panic!(
        "interleaving invariant failed: {}\n{}\nsequence (post warm-up):\n{}",
        cx.invariant,
        cx.detail,
        format_path(&cx.path)
    );
}

/// The main checker: BFS over every legal delivery order.
#[test]
fn every_interleaving_holds_invariants() {
    let report = explore(&CheckConfig::default());
    if let Some(cx) = report.violations.first() {
        report_failure(cx);
    }

    println!(
        "interleavings: explored {} states, {} transitions, max depth {}, 0 violations",
        report.states, report.transitions, report.max_depth
    );
    assert!(
        report.states > 1_000,
        "search explored only {} states; the checker is vacuous",
        report.states
    );
}

fn qty(n: u32) -> mm_core::Qty {
    mm_core::Qty::new(n).expect("quantity must be nonzero")
}

#[test]
fn fill_arrives_before_ack() {
    let mut harness = Harness::warm_up(&CheckConfig::default()).expect("warm up");
    let (id, order) = harness.first_order().expect("warm-up created an order");

    // A fill can legally race ahead of the acknowledgement.
    let fill = Event::Fill {
        at: harness.at(),
        id,
        side: order.side,
        px: order.px,
        qty: qty(order.qty),
    };
    harness.send(&fill, false).expect("fill before ack");

    let oms_order = harness.agent().oms().order(id).expect("order exists");
    assert_eq!(oms_order.filled, order.qty);
    assert_eq!(oms_order.state, OrderState::Done(Terminal::Filled));

    // The ack is now late and must be a no-op.
    let ack = Event::Ack {
        at: harness.at(),
        id,
    };
    harness.send(&ack, false).expect("late ack");
    assert_eq!(
        harness.agent().oms().order(id).expect("order exists").state,
        OrderState::Done(Terminal::Filled)
    );
}

#[test]
fn cancel_races_with_full_fill_then_too_late_to_cancel() {
    let mut harness = Harness::warm_up(&CheckConfig::default()).expect("warm up");
    let id = harness.force_cancel().expect("agent sends a cancel");
    let order = harness.order(id).cloned().expect("order exists");
    assert!(order.cancel_pending);
    assert!(order.remaining() > 0);

    // The whole order trades out before the cancel is acknowledged.
    let fill = Event::Fill {
        at: harness.at(),
        id,
        side: order.side,
        px: order.px,
        qty: qty(order.remaining()),
    };
    harness.send(&fill, false).expect("full fill");
    assert_eq!(
        harness.agent().oms().order(id).expect("order exists").state,
        OrderState::Done(Terminal::Filled)
    );

    // The too-late reject loses the race and is a no-op on a filled order.
    let too_late = Event::Reject {
        at: harness.at(),
        id,
        reason: RejectReason::TooLateToCancel,
    };
    let outcome = harness.send(&too_late, false).expect("too-late reject");
    assert_eq!(outcome.before, outcome.after);
    assert!(outcome.commands.is_empty());
    assert_eq!(
        harness.agent().oms().order(id).expect("order exists").state,
        OrderState::Done(Terminal::Filled)
    );
}

#[test]
fn duplicate_cancel_ack_after_terminal() {
    let mut harness = Harness::warm_up(&CheckConfig::default()).expect("warm up");
    let id = harness.force_cancel().expect("agent sends a cancel");

    let cancel_ack = Event::CancelAck {
        at: harness.at(),
        id,
    };
    harness.send(&cancel_ack, false).expect("cancel ack");
    assert_eq!(
        harness.agent().oms().order(id).expect("order exists").state,
        OrderState::Done(Terminal::Cancelled)
    );

    // Re-delivering the ack must not touch the agent.
    let duplicate = Event::CancelAck {
        at: harness.at(),
        id,
    };
    let outcome = harness
        .send(&duplicate, true)
        .expect("duplicate CancelAck is a no-op");
    assert_eq!(
        outcome.before, outcome.after,
        "duplicate CancelAck changed the agent"
    );
    assert!(
        outcome.commands.is_empty(),
        "duplicate CancelAck emitted commands"
    );
}
