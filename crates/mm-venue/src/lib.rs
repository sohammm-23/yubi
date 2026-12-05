//! Live tournament adapter. The only crate with async, and the only crate that
//! knows a wire format.
//!
//! # Swap point
//!
//! [`Codec`] is the only thing that sees wire types. [`JsonCodec`] is the
//! reference protocol (documented in [`json`]); when the real tournament
//! protocol arrives, a new type implements [`Codec`] and nothing else changes.
//! [`run`] and the synchronous [`step`] / [`timer`] core only see
//! [`mm_core::domain::Event`] and [`mm_core::domain::Approved`].
//!
//! # Transport
//!
//! The workspace deliberately does not depend on `futures-util`, and
//! `tokio-tungstenite` does not re-export `StreamExt` / `SinkExt`. The
//! `WebSocketStream` returned by `connect_async` therefore cannot be driven
//! without a new dependency. Instead the socket lives on one blocking task that
//! uses the blocking `tungstenite` API re-exported by `tokio-tungstenite`
//! ([`tokio_tungstenite::tungstenite`]); the async [`run`] loop drives that task
//! through channels with `tokio::select!` over inbound frames and the 50 ms
//! timer. No extra crate is added.
//!
//! # Clock
//!
//! The venue stamps book and trade frames with `ts_ns`, but every decoded
//! event is re-stamped with *our own* monotonic receive time before the agent
//! sees it (see [`step`]), and timer events use the same monotonic clock. The
//! risk gate's stale-data check compares event times against the last book
//! time, so mixing venue and local clocks would make the check meaningless;
//! using one monotonic receive clock for everything keeps it honest. The
//! venue's `ts_ns` is retained by the codec (and is checked by codec tests) but
//! is not used for staleness.
//!
//! # No public tape
//!
//! Some tournaments publish no trade tape. Then the learner cannot score
//! experts on public prints; it scores them on our own fills instead. That is
//! the existing `agent.learner.use_tape = false` config flag:
//!
//! ```text
//! cargo run --release --features live -- mm live --url <url> \
//!     --set agent.learner.use_tape=false
//! ```
//!
//! The flag is handled entirely inside `mm-core`; the venue adapter only needs
//! to pass trade frames through when the venue sends them.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use mm_core::agent::Agent;
use mm_core::domain::{Approved, Event, Nanos, Position};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{self, Message};

pub mod json;

pub use json::{CodecError, JsonCodec};

/// How often a timer event is injected, regardless of market traffic.
const TIMER_PERIOD: Duration = Duration::from_millis(50);
/// Read timeout on the blocking socket. Bounds how long a queued outbound
/// command waits when no inbound frame arrives.
const READ_POLL: Duration = Duration::from_millis(5);
/// Bounded channels between the async loop and the blocking socket task.
const INBOUND_CAPACITY: usize = 1024;
const OUTBOUND_CAPACITY: usize = 1024;

/// Translates between wire frames and domain events/commands.
///
/// Wire types never leave a codec.
pub trait Codec {
    type Error: std::error::Error + Send + Sync + 'static;

    fn decode(&mut self, frame: &[u8], out: &mut Vec<Event>) -> Result<(), Self::Error>;

    fn encode(&mut self, command: &Approved) -> Vec<u8>;

    fn resync(&mut self) -> Vec<Vec<u8>>;
}

/// Why the live loop stopped.
#[derive(Debug, thiserror::Error)]
pub enum VenueError {
    #[error("websocket error: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("codec error: {0}")]
    Codec(String),
    #[error("connection closed")]
    Closed,
}

/// Counters from one live session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunSummary {
    /// Frames received from the venue and decoded.
    pub frames_in: u64,
    /// Frames encoded and handed to the socket (including resync frames).
    pub frames_out: u64,
    /// Fill events applied to the agent.
    pub fills: u64,
    /// The agent's final position in lots.
    pub position: Position,
}

/// What one decoded frame produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepReport {
    /// Encoded outbound frames, in command order.
    pub frames: Vec<Vec<u8>>,
    /// Fill events applied to the agent by this frame.
    pub fills: u64,
}

/// Decode one frame, step the agent, and encode the approved commands.
///
/// Every decoded event is re-stamped with `now`, our monotonic receive time, so
/// the agent compares like with like (see the module docs). A sequence gap is
/// recovered here: the partial decode is discarded and the codec's resync
/// frames are returned so the caller can send them.
pub fn step<C: Codec>(
    codec: &mut C,
    agent: &mut Agent,
    frame: &[u8],
    now: Nanos,
) -> Result<Vec<Vec<u8>>, C::Error> {
    Ok(step_report(codec, agent, frame, now)?.frames)
}

/// [`step`] plus the fill count, for [`run`]'s summary.
pub fn step_report<C: Codec>(
    codec: &mut C,
    agent: &mut Agent,
    frame: &[u8],
    now: Nanos,
) -> Result<StepReport, C::Error> {
    let mut events = Vec::new();
    if let Err(error) = codec.decode(frame, &mut events) {
        if is_sequence_gap(&error) {
            return Ok(StepReport {
                frames: codec.resync(),
                fills: 0,
            });
        }
        return Err(error);
    }
    Ok(apply(codec, agent, &events, now))
}

/// Inject one `Timer` event and encode whatever the agent emits.
pub fn timer<C: Codec>(codec: &mut C, agent: &mut Agent, now: Nanos) -> Vec<Vec<u8>> {
    let events = [Event::Timer { at: now }];
    apply(codec, agent, &events, now).frames
}

/// Connect, decode frames, step the agent, and send approved commands.
///
/// Stops cleanly when the venue closes the connection, returning a summary.
pub async fn run<C: Codec>(
    url: &str,
    mut codec: C,
    mut agent: Agent,
) -> Result<RunSummary, VenueError> {
    let (in_tx, mut in_rx) = mpsc::channel::<Result<Vec<u8>, VenueError>>(INBOUND_CAPACITY);
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(OUTBOUND_CAPACITY);
    let (ready_tx, ready_rx) = oneshot::channel::<Result<(), VenueError>>();

    let url = url.to_owned();
    let socket = tokio::task::spawn_blocking(move || socket_task(url, ready_tx, in_tx, out_rx));

    match ready_rx.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(error),
        // The socket task panicked or exited before reporting ready.
        Err(_) => return Err(VenueError::Closed),
    }

    let start = Instant::now();
    let mut frames_in: u64 = 0;
    let mut frames_out: u64 = 0;
    let mut fills: u64 = 0;

    // On every (re)connect, ask for a fresh snapshot. This is the same resync
    // path a sequence gap takes.
    for frame in codec.resync() {
        frames_out = frames_out.saturating_add(1);
        if out_tx.send(frame).await.is_err() {
            return Err(VenueError::Closed);
        }
    }

    let mut ticker = tokio::time::interval(TIMER_PERIOD);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The first interval tick fires immediately; consume it so timers are
    // spaced by TIMER_PERIOD from the start of the session.
    ticker.tick().await;

    'session: loop {
        tokio::select! {
            message = in_rx.recv() => {
                match message {
                    Some(Ok(frame)) => {
                        frames_in = frames_in.saturating_add(1);
                        let now = monotonic_ns(start);
                        let report = step_report(&mut codec, &mut agent, &frame, now)
                            .map_err(|error| VenueError::Codec(error.to_string()))?;
                        fills = fills.saturating_add(report.fills);
                        for out in report.frames {
                            frames_out = frames_out.saturating_add(1);
                            if out_tx.send(out).await.is_err() {
                                break 'session;
                            }
                        }
                    }
                    Some(Err(VenueError::Closed)) | None => break 'session,
                    Some(Err(error)) => return Err(error),
                }
            }
            _ = ticker.tick() => {
                let now = monotonic_ns(start);
                for out in timer(&mut codec, &mut agent, now) {
                    frames_out = frames_out.saturating_add(1);
                    if out_tx.send(out).await.is_err() {
                        break 'session;
                    }
                }
            }
        }
    }

    // Dropping the outbound sender tells the socket task to close and exit.
    drop(out_tx);
    let _ = socket.await;

    Ok(RunSummary {
        frames_in,
        frames_out,
        fills,
        position: agent.oms().position(),
    })
}

/// Blocking entry point for `mm live`.
///
/// `mm-cli` has no direct tokio dependency; this keeps the runtime inside the
/// only crate that is allowed to be async.
pub fn run_blocking<C: Codec>(url: &str, codec: C, agent: Agent) -> Result<RunSummary, VenueError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run(url, codec, agent))
}

/// Drive the socket on a blocking thread.
///
/// Reads one frame at a time, flushing queued outbound frames before each read.
/// The short read timeout is what lets queued commands leave while the market
/// is quiet.
fn socket_task(
    url: String,
    ready: oneshot::Sender<Result<(), VenueError>>,
    inbound: mpsc::Sender<Result<Vec<u8>, VenueError>>,
    mut outbound: mpsc::Receiver<Vec<u8>>,
) {
    let mut socket = match tungstenite::connect(url.as_str()) {
        Ok((socket, _response)) => socket,
        Err(error) => {
            let _ = ready.send(Err(VenueError::WebSocket(error)));
            return;
        }
    };

    if let tungstenite::stream::MaybeTlsStream::Plain(tcp) = socket.get_ref()
        && let Err(error) = tcp.set_read_timeout(Some(READ_POLL))
    {
        let _ = ready.send(Err(VenueError::Io(error)));
        return;
    }

    let _ = ready.send(Ok(()));

    loop {
        // Flush everything the async loop has queued.
        loop {
            match outbound.try_recv() {
                Ok(frame) => {
                    if let Err(error) = send_frame(&mut socket, frame) {
                        signal_error(&inbound, error);
                        return;
                    }
                }
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    let _ = socket.close(None);
                    return;
                }
            }
        }

        match socket.read() {
            Ok(Message::Text(text)) => {
                let bytes = text.as_str().as_bytes().to_vec();
                if inbound.blocking_send(Ok(bytes)).is_err() {
                    return;
                }
            }
            Ok(Message::Binary(bytes)) => {
                if inbound.blocking_send(Ok(bytes.to_vec())).is_err() {
                    return;
                }
            }
            Ok(Message::Ping(payload)) => {
                if let Err(error) = socket.send(Message::Pong(payload)) {
                    signal_error(&inbound, error);
                    return;
                }
            }
            Ok(Message::Pong(_) | Message::Frame(_)) => {}
            Ok(Message::Close(_)) => {
                let _ = inbound.blocking_send(Err(VenueError::Closed));
                return;
            }
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                // No frame this poll; loop back to flush outbound commands.
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                let _ = inbound.blocking_send(Err(VenueError::Closed));
                return;
            }
            Err(error) => {
                signal_error(&inbound, error);
                return;
            }
        }
    }
}

/// Encode one outbound frame as a text message when it is UTF-8, else binary.
fn send_frame<S: Read + Write>(
    socket: &mut tungstenite::WebSocket<S>,
    frame: Vec<u8>,
) -> Result<(), tungstenite::Error> {
    let message = match String::from_utf8(frame) {
        Ok(text) => Message::Text(text.into()),
        Err(error) => Message::Binary(error.into_bytes().into()),
    };
    socket.send(message)
}

/// Report a transport error to the async loop, ignoring a closed channel.
fn signal_error(inbound: &mpsc::Sender<Result<Vec<u8>, VenueError>>, error: tungstenite::Error) {
    let _ = inbound.blocking_send(Err(VenueError::WebSocket(error)));
}

/// Decode a slice of events, step the agent, and encode the approved commands.
fn apply<C: Codec>(codec: &mut C, agent: &mut Agent, events: &[Event], now: Nanos) -> StepReport {
    let mut frames = Vec::new();
    let mut approved = Vec::new();
    let mut fills: u64 = 0;
    for event in events {
        if matches!(event, Event::Fill { .. }) {
            fills = fills.saturating_add(1);
        }
        let timed = with_time(event, now);
        approved.clear();
        agent.on_event(&timed, &mut approved);
        for command in &approved {
            frames.push(codec.encode(command));
        }
    }
    StepReport { frames, fills }
}

/// Clone an event with `at` replaced by our monotonic receive time.
fn with_time(event: &Event, now: Nanos) -> Event {
    let mut event = event.clone();
    match &mut event {
        Event::Book { at, .. }
        | Event::Trade { at, .. }
        | Event::Ack { at, .. }
        | Event::Fill { at, .. }
        | Event::CancelAck { at, .. }
        | Event::Reject { at, .. }
        | Event::Timer { at } => *at = now,
    }
    event
}

/// Whether a codec error is a sequence gap that the resync frames can recover.
///
/// The `Codec` trait keeps its error generic, so the reference codec's
/// [`CodecError::SequenceGap`] is recognised by downcast. A future codec should
/// use [`CodecError`] (or carry a `SequenceGap` inside it) to participate.
fn is_sequence_gap<E>(error: &E) -> bool
where
    E: std::error::Error + 'static,
{
    let error: &(dyn std::error::Error + 'static) = error;
    matches!(
        error.downcast_ref::<CodecError>(),
        Some(CodecError::SequenceGap { .. })
    )
}

/// Nanoseconds since `start`, saturating at `u64::MAX`.
fn monotonic_ns(start: Instant) -> Nanos {
    let elapsed = start.elapsed().as_nanos();
    Nanos(u64::try_from(elapsed).unwrap_or(u64::MAX))
}
