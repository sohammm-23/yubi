//! Property tests for the full agent: quoting, fills, and the risk gate.
//!
//! The simulator is not used here. The test drives [`mm_core::Agent`] with an
//! abstract sequence of market events and venue acknowledgements, then checks
//! the invariants from `docs/SPEC.md` section 11 after every event.

use mm_core::{
    Agent, AgentConfig, Approved, BookView, Command, DefensiveParams, Event, GlftParams, Learner,
    LearnerConfig, Level, Nanos, OrderId, OrderState, Policy, Position, Px, Qty, RiskConfig, Side,
    SignalConfig, Signals, TapeTrade,
};
use proptest::prelude::*;

const FAIR: i64 = 10_000;
const MAX_POSITION: i64 = 10;

fn config() -> AgentConfig {
    AgentConfig {
        quote: mm_core::config::QuoteConfig::NEUTRAL,
        signals: SignalConfig {
            depth_cap: 10,
            vol_halflife_events: 50.0,
            flow_halflife_events: 50.0,
            impact_horizon_events: 5,
            impact_halflife_events: 100.0,
            flow_impact_max: 2.0,
            intensity_refit_events: 500,
            intensity_min_fills: 20,
            default_a: 1.0,
            default_k: 1.5,
            markout_halflife_events: 50.0,
            jump_sigmas: 1e9,
            jump_cooldown_events: 20,
            warmup_events: 3,
            min_sigma: 0.05,
            max_sigma: 1e9,
            fair_clamp_ticks: 1e9,
            toxicity_long_weight: 0.0,
        },
        learner: LearnerConfig {
            eta: 0.1,
            forget: 0.99,
            scale_halflife: 100.0,
            use_tape: true,
            portfolio: vec![
                Policy::Glft(GlftParams {
                    gamma: 0.1,
                    spread_mult: 0.7,
                    flow_weight: 0.0,
                    toxicity_weight: 1.0,
                    jump_widen_sigmas: 2.0,
                    size: 3,
                }),
                Policy::Glft(GlftParams {
                    gamma: 0.1,
                    spread_mult: 1.6,
                    flow_weight: 1.0,
                    toxicity_weight: 1.0,
                    jump_widen_sigmas: 2.0,
                    size: 3,
                }),
                Policy::Defensive(DefensiveParams {
                    half_spread_sigmas: 1.5,
                    size: 1,
                }),
            ],
        },
        risk: RiskConfig {
            max_position: MAX_POSITION,
            max_order_qty: 4,
            max_open_orders: 4,
            price_band_sigmas: 8.0,
            min_band_ticks: 25,
            max_msgs_per_sec: 1_000,
            stale_after_ns: 1_000_000,
            max_drawdown: 1_000_000,
            max_band_ticks: i64::MAX / 4,
        },
    }
}

fn qty(n: u32) -> Qty {
    match Qty::new(n) {
        Some(q) => q,
        None => panic!("quantity must be positive"),
    }
}

fn side(is_bid: bool) -> Side {
    if is_bid { Side::Bid } else { Side::Ask }
}

#[derive(Debug, Clone)]
enum Op {
    Book { bid: i64, ask: i64 },
    Trade { side: Side, px: Px, qty: u32 },
    Ack { target: u8 },
    PartialFill { target: u8, qty: u32 },
    Timer { advance: u64 },
}

fn arb_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (FAIR - 50..=FAIR - 1, 1i64..=100).prop_map(|(bid, spread)| Op::Book {
            bid,
            ask: bid + spread,
        }),
        (any::<bool>(), FAIR - 50..=FAIR + 50, 1u32..=5).prop_map(|(is_bid, px, qty)| {
            Op::Trade {
                side: side(is_bid),
                px: Px(px),
                qty,
            }
        }),
        any::<u8>().prop_map(|target| Op::Ack { target }),
        (any::<u8>(), 1u32..=4).prop_map(|(target, qty)| Op::PartialFill { target, qty }),
        (0u64..=2_000_000).prop_map(|advance| Op::Timer { advance }),
    ]
}

struct Harness {
    agent: Agent,
    cfg: AgentConfig,
    now: u64,
}

impl Harness {
    fn new() -> Self {
        Self {
            agent: Agent::new(config()),
            cfg: config(),
            now: 0,
        }
    }

    fn open_ids(&self) -> Vec<OrderId> {
        self.agent
            .oms()
            .orders()
            .filter(|order| !matches!(order.state, OrderState::Done(_)))
            .map(|order| order.id)
            .collect()
    }

    /// Resolve a generator target to one of the agent's non-terminal orders.
    fn resolve(&self, target: u8) -> Option<OrderId> {
        let ids = self.open_ids();
        if ids.is_empty() {
            return None;
        }
        Some(ids[usize::from(target) % ids.len()])
    }

    fn deliver(&mut self, event: Event) -> Vec<Approved> {
        let mut out = Vec::new();
        self.agent.on_event(&event, &mut out);
        out
    }

    fn apply(&mut self, op: &Op) {
        match op {
            Op::Book { bid, ask } => {
                self.now = self.now.saturating_add(1);
                let event = Event::Book {
                    at: Nanos(self.now),
                    view: BookView {
                        bid: Some(Level {
                            px: Px(*bid),
                            qty: 5,
                        }),
                        ask: Some(Level {
                            px: Px(*ask),
                            qty: 5,
                        }),
                    },
                };
                let out = self.deliver(event);
                self.check(&out);
            }
            Op::Trade { side, px, qty } => {
                self.now = self.now.saturating_add(1);
                let event = Event::Trade {
                    at: Nanos(self.now),
                    trade: TapeTrade {
                        px: *px,
                        qty: qty_value(*qty),
                        aggressor: *side,
                    },
                };
                let out = self.deliver(event);
                self.check(&out);
            }
            Op::Ack { target } => {
                let Some(id) = self.resolve(*target) else {
                    return;
                };
                self.now = self.now.saturating_add(1);
                let out = self.deliver(Event::Ack {
                    at: Nanos(self.now),
                    id,
                });
                self.check(&out);
            }
            Op::PartialFill { target, qty } => {
                let Some(id) = self.resolve(*target) else {
                    return;
                };
                let Some(order) = self.agent.oms().order(id) else {
                    return;
                };
                let remaining = order.qty.get().saturating_sub(order.filled);
                if remaining == 0 {
                    return;
                }
                let side = order.side;
                let px = order.px;
                let filled = (*qty).min(remaining);
                self.now = self.now.saturating_add(1);
                let out = self.deliver(Event::Fill {
                    at: Nanos(self.now),
                    id,
                    side,
                    px,
                    qty: qty_value(filled),
                });
                self.check(&out);
            }
            Op::Timer { advance } => {
                self.now = self.now.saturating_add((*advance).max(1));
                let out = self.deliver(Event::Timer {
                    at: Nanos(self.now),
                });
                self.check(&out);
            }
        }
    }

    fn check(&self, out: &[Approved]) {
        // (1) Our own non-terminal quotes never cross.
        let mut max_bid: Option<Px> = None;
        let mut min_ask: Option<Px> = None;
        for order in self.agent.oms().orders() {
            if matches!(order.state, OrderState::Done(_)) {
                continue;
            }
            match order.side {
                Side::Bid => {
                    max_bid = Some(match max_bid {
                        Some(px) => px.max(order.px),
                        None => order.px,
                    });
                }
                Side::Ask => {
                    min_ask = Some(match min_ask {
                        Some(px) => px.min(order.px),
                        None => order.px,
                    });
                }
            }
        }
        if let (Some(bid), Some(ask)) = (max_bid, min_ask) {
            assert!(
                bid < ask,
                "own bid {} is not below own ask {}",
                bid.0,
                ask.0
            );
        }

        // (2) Every place is post-only and inside the risk band.
        for approved in out {
            if let Command::Place { px, post_only, .. } = approved.command() {
                assert!(*post_only, "a place was not post-only");
                let snapshot = self.agent.signals().snapshot();
                let Some(snapshot) = snapshot else {
                    panic!("a place was emitted without a snapshot");
                };
                let band = (self.cfg.risk.price_band_sigmas * snapshot.sigma)
                    .max(self.cfg.risk.min_band_ticks as f64);
                let distance = (px.0 as f64 - snapshot.fair).abs();
                assert!(
                    distance <= band + 1e-9,
                    "place at {} is {distance} from fair {}, band {band}",
                    px.0,
                    snapshot.fair,
                );
            }
        }

        // (3) Worst-case position, counting in-flight orders.
        let exposure = self.agent.oms().exposure();
        assert!(
            exposure.worst_long <= MAX_POSITION,
            "worst_long {} > {}",
            exposure.worst_long,
            MAX_POSITION,
        );
        assert!(
            exposure.worst_short >= -MAX_POSITION,
            "worst_short {} < -{}",
            exposure.worst_short,
            MAX_POSITION,
        );
    }
}

fn qty_value(n: u32) -> Qty {
    qty(n)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

    #[test]
    fn agent_invariants_hold_under_random_events(ops in prop::collection::vec(arb_op(), 0..=40)) {
        let mut harness = Harness::new();
        for op in &ops {
            harness.apply(op);
        }
    }
}

/// Deterministic small PRNG for the plain quote-crossing test below.
fn xorshift(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

/// Uniform in `[0, 1)` without pulling the sim's RNG into `mm-core`.
fn unit(state: &mut u64) -> f64 {
    (xorshift(state) >> 11) as f64 / (1u64 << 53) as f64
}

#[test]
fn learner_quote_never_crosses() {
    let cfg = config();
    let mut learner = Learner::new(&cfg.learner, cfg.risk.max_position);
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;

    for _ in 0..2_000 {
        let fair = 9_500.0 + unit(&mut seed) * 1_000.0;
        let microprice = fair + (unit(&mut seed) - 0.5) * 4.0;
        let signals = Signals {
            fair,
            microprice,
            sigma: 0.05 + unit(&mut seed) * 2.0,
            flow: (unit(&mut seed) - 0.5) * 10.0,
            flow_impact: unit(&mut seed) * 2.0,
            a: 0.5 + unit(&mut seed) * 2.5,
            k: 0.5 + unit(&mut seed) * 2.5,
            adverse_bid: unit(&mut seed) * 5.0,
            adverse_ask: unit(&mut seed) * 5.0,
            jump_guard: xorshift(&mut seed).is_multiple_of(4),
            best_bid: Some(Px(fair.floor() as i64 - 1)),
            best_ask: Some(Px(fair.ceil() as i64 + 1)),
        };
        let position =
            Position((xorshift(&mut seed) % (2 * MAX_POSITION as u64 + 1)) as i64 - MAX_POSITION);

        let quotes = learner.decide(&signals, position);
        if let (Some(bid), Some(ask)) = (quotes.bid, quotes.ask) {
            assert!(
                bid.px < ask.px,
                "learner bid {} >= ask {} (fair {})",
                bid.px,
                ask.px,
                fair
            );
        }
    }
}
