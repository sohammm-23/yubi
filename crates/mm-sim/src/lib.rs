//! Order book, value path, adversaries, and event loop.

// The spec fixes `&mut Vec` in adversary output signatures.
#![allow(clippy::ptr_arg)]

pub mod adversary;
pub mod book;
pub mod dist;
pub mod market;
pub mod value;

pub use adversary::{
    AdvAction, Adversary, BackgroundParams, FlowManipulatorParams, InformedParams,
    LatencyArbParams, NoiseParams, SpooferParams, SweeperParams,
};
pub use book::{Book, MatchFill, OrderRequest, ParticipantId, Resting, SubmitResult, Tif};
pub use market::{FillRecord, MakerOutcome, MarketSpec, RunLog, participant_rng, run};
pub use value::{Oracle, ValueParams, ValuePath};
