//! Property tests for the risk gate and the OMS.

use mm_core::{
    Cash, Command, Event, Exposure, GateState, Nanos, Oms, OrderId, Position, Px, Qty,
    RejectReason, RiskConfig, RiskContext, RiskGate, Side,
};
use proptest::prelude::*;

fn prop_cfg() -> RiskConfig {
    RiskConfig {
        max_position: 10,
        max_order_qty: 5,
        max_open_orders: 4,
        price_band_sigmas: 2.0,
        min_band_ticks: 3,
        max_msgs_per_sec: 6,
        stale_after_ns: 1_000_000,
        max_drawdown: 100,
        max_band_ticks: i64::MAX / 4,
    }
}

fn side(is_bid: bool) -> Side {
    if is_bid { Side::Bid } else { Side::Ask }
}

#[derive(Debug, Clone)]
enum CmdSpec {
    Place {
        side: Side,
        px: Px,
        qty: u32,
        post_only: bool,
    },
    Cancel {
        id: OrderId,
    },
}

fn arb_cmd_spec() -> impl Strategy<Value = CmdSpec> {
    prop_oneof![
        (any::<bool>(), any::<bool>(), 85i64..=115, 1u32..=50).prop_map(
            |(is_bid, post_only, px, qty)| CmdSpec::Place {
                side: side(is_bid),
                px: Px(px),
                qty,
                post_only,
            }
        ),
        // Cancel ids live in a separate range so every command id in a batch
        // is unique, which makes the subsequence check unambiguous.
        (0u64..500).prop_map(|id| CmdSpec::Cancel {
            id: OrderId(1_000_000 + id),
        }),
    ]
}

/// Exposure that already respects `max_position = 10` on both sides.
fn arb_exposure() -> impl Strategy<Value = Exposure> {
    (-10i64..=10).prop_flat_map(|position| {
        let max_buy = 10 - position;
        let max_sell = 10 + position;
        (0i64..=max_buy, 0i64..=max_sell, 0u32..=4).prop_map(
            move |(open_buy, open_sell, open_orders)| Exposure {
                position,
                open_buy,
                open_sell,
                worst_long: position + open_buy,
                worst_short: position - open_sell,
                open_orders,
            },
        )
    })
}

fn arb_round() -> impl Strategy<Value = (Vec<CmdSpec>, RiskContext)> {
    (
        prop::collection::vec(arb_cmd_spec(), 0..=8),
        arb_exposure(),
        (
            2_000_000u64..=5_000_000_000u64,
            0u64..=2_000_000u64,
            0i64..=2_000i64,
            any::<bool>(),
        ),
        (
            prop::option::of(90i64..=110),
            prop::option::of(90i64..=110),
            prop::option::of(80i64..=120),
            prop::option::of(80i64..=120),
        ),
        (9_500u32..=10_500u32, 0u32..=300u32),
    )
        .prop_map(
            |(
                specs,
                exposure,
                (now, age, equity, has_violation),
                (best_bid, best_ask, own_bid, own_ask),
                (fair_x100, sigma_x100),
            )| {
                let ctx = RiskContext {
                    now: Nanos(now),
                    exposure,
                    fair: f64::from(fair_x100) / 100.0,
                    sigma: f64::from(sigma_x100) / 100.0,
                    best_bid: best_bid.map(Px),
                    best_ask: best_ask.map(Px),
                    own_bid: own_bid.map(Px),
                    own_ask: own_ask.map(Px),
                    last_book_at: Some(Nanos(now.saturating_sub(age))),
                    equity,
                    has_violation,
                };
                (specs, ctx)
            },
        )
}

fn build_commands(specs: &[CmdSpec]) -> Vec<Command> {
    let mut cmds = Vec::with_capacity(specs.len());
    let mut next_id = 1u64;
    for spec in specs {
        match *spec {
            CmdSpec::Place {
                side,
                px,
                qty,
                post_only,
            } => {
                cmds.push(Command::Place {
                    id: OrderId(next_id),
                    side,
                    px,
                    qty: Qty::new(qty).expect("generated quantity is nonzero"),
                    post_only,
                });
                next_id += 1;
            }
            CmdSpec::Cancel { id } => cmds.push(Command::Cancel { id }),
        }
    }
    cmds
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// (a) The gate only ever drops or shrinks, preserves order, always passes
    /// cancels, and never lets running exposure breach the position limit.
    #[test]
    fn gate_output_respects_limits(rounds in prop::collection::vec(arb_round(), 1..=4)) {
        let cfg = prop_cfg();
        let mut gate = RiskGate::new(&cfg);

        for (specs, ctx) in rounds {
            let cmds = build_commands(&specs);
            let mut out = Vec::new();
            gate.check(&cmds, &ctx, &mut out);

            let cancels_in = cmds
                .iter()
                .filter(|cmd| matches!(cmd, Command::Cancel { .. }))
                .count();
            let mut cancels_out = 0usize;
            let mut cursor = 0usize;
            let mut running = ctx.exposure;

            for approved in &out {
                let (id, is_place) = match approved.command() {
                    Command::Place { id, .. } => (*id, true),
                    Command::Cancel { id } => (*id, false),
                };

                // Approved commands stay in input order: find this id at or
                // after the cursor.
                let mut found = None;
                for (index, cmd) in cmds.iter().enumerate().skip(cursor) {
                    let cmd_id = match cmd {
                        Command::Place { id, .. } => *id,
                        Command::Cancel { id } => *id,
                    };
                    if cmd_id == id {
                        found = Some(index);
                        break;
                    }
                }
                let index = found.expect("approved command must come from the input");
                cursor = index + 1;

                match (&cmds[index], approved.command()) {
                    (
                        Command::Place { qty: input_qty, .. },
                        Command::Place { qty: output_qty, side, .. },
                    ) => {
                        prop_assert!(
                            output_qty.get() <= input_qty.get(),
                            "gate grew an order: {} -> {}",
                            input_qty.get(),
                            output_qty.get(),
                        );
                        let qty_i = i64::from(output_qty.get());
                        match side {
                            Side::Bid => {
                                running.open_buy = running.open_buy.saturating_add(qty_i);
                                running.worst_long =
                                    running.position.saturating_add(running.open_buy);
                            }
                            Side::Ask => {
                                running.open_sell = running.open_sell.saturating_add(qty_i);
                                running.worst_short =
                                    running.position.saturating_sub(running.open_sell);
                            }
                        }
                        prop_assert!(
                            running.worst_long <= cfg.max_position,
                            "worst_long {} breached {}",
                            running.worst_long,
                            cfg.max_position,
                        );
                        prop_assert!(
                            running.worst_short >= -cfg.max_position,
                            "worst_short {} breached {}",
                            running.worst_short,
                            -cfg.max_position,
                        );
                    }
                    (Command::Cancel { .. }, Command::Cancel { .. }) => {
                        cancels_out += 1;
                    }
                    _ => prop_assert!(false, "approved command changed kind"),
                }

                prop_assert!(
                    is_place || matches!(approved.command(), Command::Cancel { .. }),
                    "unexpected command kind",
                );
            }

            prop_assert_eq!(cancels_in, cancels_out, "every input cancel must pass");

            if gate.state() == GateState::Killed {
                prop_assert!(
                    !out
                        .iter()
                        .any(|approved| matches!(approved.command(), Command::Place { .. })),
                    "killed gate approved a place",
                );
            }
        }
    }
}

#[derive(Debug, Clone)]
enum Op {
    Place {
        side: Side,
        px: Px,
        qty: u32,
    },
    Ack {
        target: u8,
    },
    Fill {
        target: u8,
        side: Side,
        px: Px,
        qty: u32,
    },
    FillUnknown {
        side: Side,
        px: Px,
        qty: u32,
    },
    CancelSent {
        target: u8,
    },
    CancelAck {
        target: u8,
    },
    Reject {
        target: u8,
        too_late: bool,
    },
    Duplicate,
}

fn arb_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (any::<bool>(), 90i64..=110, 1u32..=10).prop_map(|(is_bid, px, qty)| Op::Place {
            side: side(is_bid),
            px: Px(px),
            qty,
        }),
        any::<u8>().prop_map(|target| Op::Ack { target }),
        (any::<u8>(), any::<bool>(), 90i64..=110, 1u32..=10).prop_map(
            |(target, is_bid, px, qty)| Op::Fill {
                target,
                side: side(is_bid),
                px: Px(px),
                qty,
            }
        ),
        (any::<bool>(), 90i64..=110, 1u32..=10).prop_map(|(is_bid, px, qty)| Op::FillUnknown {
            side: side(is_bid),
            px: Px(px),
            qty,
        }),
        any::<u8>().prop_map(|target| Op::CancelSent { target }),
        any::<u8>().prop_map(|target| Op::CancelAck { target }),
        (any::<u8>(), any::<bool>()).prop_map(|(target, too_late)| Op::Reject { target, too_late }),
        Just(Op::Duplicate),
    ]
}

fn arb_exposure_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (any::<bool>(), 90i64..=110, 1u32..=10).prop_map(|(is_bid, px, qty)| Op::Place {
            side: side(is_bid),
            px: Px(px),
            qty,
        }),
        (any::<u8>(), any::<bool>(), 90i64..=110, 1u32..=10).prop_map(
            |(target, is_bid, px, qty)| Op::Fill {
                target,
                side: side(is_bid),
                px: Px(px),
                qty,
            }
        ),
        (any::<bool>(), 90i64..=110, 1u32..=10).prop_map(|(is_bid, px, qty)| Op::FillUnknown {
            side: side(is_bid),
            px: Px(px),
            qty,
        }),
        Just(Op::Duplicate),
    ]
}

/// Drives an [`Oms`] from random operations, tracking the reference position and
/// cash implied by every delivered fill.
struct Tester {
    oms: Oms,
    placed: Vec<OrderId>,
    reference_position: i64,
    reference_cash: i64,
    now: u64,
    last_venue: Option<Event>,
    unknown_id: u64,
}

impl Tester {
    fn new() -> Self {
        Self {
            oms: Oms::new(),
            placed: Vec::new(),
            reference_position: 0,
            reference_cash: 0,
            now: 0,
            last_venue: None,
            unknown_id: 1_000_000,
        }
    }

    fn tick(&mut self) -> Nanos {
        self.now += 1;
        Nanos(self.now)
    }

    /// Resolve a generator target to a placed order, the unknown id, or (when
    /// no order has been placed yet) the unknown id.
    fn resolve(&self, target: u8) -> OrderId {
        if self.placed.is_empty() {
            return OrderId(self.unknown_id);
        }
        let index = usize::from(target) % (self.placed.len() + 1);
        if index == self.placed.len() {
            OrderId(self.unknown_id)
        } else {
            self.placed[index]
        }
    }

    fn deliver(&mut self, event: Event) {
        if let Event::Fill { side, px, qty, .. } = &event {
            let sign = side.sign();
            self.reference_position += sign * i64::from(qty.get());
            self.reference_cash -= sign * px.0 * i64::from(qty.get());
        }
        let _ = self.oms.on_event(&event);
        self.last_venue = Some(event);
    }

    fn apply(&mut self, op: &Op) {
        match op {
            Op::Place { side, px, qty } => {
                let id = self.oms.next_id();
                self.oms.on_sent(&Command::Place {
                    id,
                    side: *side,
                    px: *px,
                    qty: Qty::new(*qty).expect("generated quantity is nonzero"),
                    post_only: true,
                });
                self.placed.push(id);
            }
            Op::Ack { target } => {
                let at = self.tick();
                let id = self.resolve(*target);
                self.deliver(Event::Ack { at, id });
            }
            Op::Fill {
                target,
                side,
                px,
                qty,
            } => {
                let at = self.tick();
                let id = self.resolve(*target);
                self.deliver(Event::Fill {
                    at,
                    id,
                    side: *side,
                    px: *px,
                    qty: Qty::new(*qty).expect("generated quantity is nonzero"),
                });
            }
            Op::FillUnknown { side, px, qty } => {
                let at = self.tick();
                self.deliver(Event::Fill {
                    at,
                    id: OrderId(self.unknown_id),
                    side: *side,
                    px: *px,
                    qty: Qty::new(*qty).expect("generated quantity is nonzero"),
                });
            }
            Op::CancelSent { target } => {
                let id = self.resolve(*target);
                self.oms.on_sent(&Command::Cancel { id });
            }
            Op::CancelAck { target } => {
                let at = self.tick();
                let id = self.resolve(*target);
                self.deliver(Event::CancelAck { at, id });
            }
            Op::Reject { target, too_late } => {
                let at = self.tick();
                let id = self.resolve(*target);
                let reason = if *too_late {
                    RejectReason::TooLateToCancel
                } else {
                    RejectReason::Other
                };
                self.deliver(Event::Reject { at, id, reason });
            }
            Op::Duplicate => {
                if let Some(event) = self.last_venue.clone() {
                    self.deliver(event);
                }
            }
        }
    }

    fn check_position_and_cash(&self) {
        assert_eq!(
            self.oms.position(),
            Position(self.reference_position),
            "OMS position diverged from the reference fill sum"
        );
        assert_eq!(
            self.oms.cash(),
            Cash(self.reference_cash),
            "OMS cash diverged from the reference fill sum"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// (b) A fill is never dropped: position and cash always match the sum over
    /// every delivered fill, whatever the order state.
    #[test]
    fn oms_never_drops_a_fill(ops in prop::collection::vec(arb_op(), 0..=60)) {
        let mut tester = Tester::new();
        for op in &ops {
            tester.apply(op);
            tester.check_position_and_cash();
        }
    }

    /// (c) Exposure always brackets position.
    #[test]
    fn exposure_brackets_position(ops in prop::collection::vec(arb_exposure_op(), 0..=60)) {
        let mut tester = Tester::new();
        for op in &ops {
            tester.apply(op);
            let exposure = tester.oms.exposure();
            prop_assert!(exposure.open_buy >= 0, "negative open buy");
            prop_assert!(exposure.open_sell >= 0, "negative open sell");
            prop_assert!(
                exposure.worst_long >= exposure.position,
                "worst_long below position"
            );
            prop_assert!(
                exposure.position >= exposure.worst_short,
                "worst_short above position"
            );
            prop_assert_eq!(
                exposure.worst_long,
                exposure.position + exposure.open_buy,
                "worst_long is not position + open_buy"
            );
            prop_assert_eq!(
                exposure.worst_short,
                exposure.position - exposure.open_sell,
                "worst_short is not position - open_sell"
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    /// (d) No approved place is outside the absolute live band, the old
    /// sigma-scaled band cannot open it, and no approved price is
    /// non-positive or large enough to overflow `px * max_order_qty`.
    #[test]
    fn approved_places_respect_the_absolute_band(
        fair_milli in -100_000i64..100_000,
        sigma_milli in 0u32..100_000,
        px in -200_000i64..200_000,
        qty in 1u32..=50,
        is_bid in any::<bool>(),
        post_only in any::<bool>(),
    ) {
        let mut cfg = prop_cfg();
        cfg.max_band_ticks = 6;
        cfg.price_band_sigmas = 1e9; // effectively unbounded sigma band
        cfg.min_band_ticks = 1;
        cfg.max_position = 1_000;
        cfg.max_order_qty = 50;
        cfg.max_open_orders = 10;

        let ctx = RiskContext {
            now: Nanos(10_000),
            exposure: Exposure::default(),
            fair: fair_milli as f64 / 1_000.0,
            sigma: sigma_milli as f64 / 1_000.0,
            best_bid: Some(Px(px - 1)),
            best_ask: Some(Px(px + 1)),
            own_bid: None,
            own_ask: None,
            last_book_at: Some(Nanos(9_999)),
            equity: 0,
            has_violation: false,
        };
        let cmd = Command::Place {
            id: OrderId(1),
            side: side(is_bid),
            px: Px(px),
            qty: Qty::new(qty).expect("generated quantity is nonzero"),
            post_only,
        };

        let mut gate = RiskGate::new(&cfg);
        let mut out = Vec::new();
        gate.check(&[cmd], &ctx, &mut out);

        for approved in &out {
            if let Command::Place { px, .. } = approved.command() {
                prop_assert!(*px > Px(0), "approved non-positive price {px:?}");
                prop_assert!(
                    (px.0 as f64 - ctx.fair).abs() <= cfg.max_band_ticks as f64 + 1e-9,
                    "approved place {} is outside the {}-tick band around {}",
                    px.0,
                    cfg.max_band_ticks,
                    ctx.fair,
                );
                prop_assert!(
                    px.0.checked_mul(i64::from(cfg.max_order_qty)).is_some(),
                    "approved price {} overflows cash arithmetic",
                    px.0,
                );
            }
        }
    }
}
