//! One consumer's stream of one terminal (design section 6.1): the type the UI holds, whatever backend runs the
//! terminal.
//!
//! An [`Attachment`] receives the ordered items and owns the stream; an [`AttachmentHandle`] sends to it from any
//! thread. A backend adapter provides the two small traits [`ItemSource`] and [`AttachmentControl`]; the rules
//! that must be the same for every backend (an observer changes nothing, the counters, the generation) live here
//! and not in the adapters.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
use std::time::Duration;

use crate::model::Capability;
use crate::stream::{
    AttachMode, AttachmentCounters, AutomaticOutcome, DisplayFacts, Input, InputError,
    OwnershipOutcome, ResizeOutcome, SizeClaim, StreamItem, Ticket,
};

/// Where an attachment's items come from. Implemented by each backend adapter.
pub trait ItemSource: Send {
    /// Waits for the next item.
    ///
    /// * `timeout` - the longest wait.
    ///
    /// Returns the item, `Err(Timeout)` when none came, or `Err(Disconnected)` after the `Ended` item was taken.
    fn recv_timeout(&mut self, timeout: Duration) -> Result<StreamItem, RecvTimeoutError>;

    /// Takes the next item if there is one.
    ///
    /// Returns the item, `Err(Empty)` when none is waiting, or `Err(Disconnected)` after the `Ended` item was taken.
    fn try_recv(&mut self) -> Result<StreamItem, TryRecvError>;

    /// A short text about how the stream ended that the adapter could not express as an `EndReason` (for example
    /// the core's own words for a close it does not know). Without secrets; meant for logs.
    fn end_note(&self) -> Option<String> {
        None
    }
}

/// What an adapter does with the calls of one attachment. Every call is non-blocking.
///
/// The library has already checked the attach mode and counted the call when it gets here, so an implementation
/// only turns the call into its backend's messages.
pub trait AttachmentControl: Send + Sync {
    /// Queues one input as a whole, or refuses it with nothing sent.
    fn send(&self, input: Input) -> Result<Ticket, InputError>;
    /// Queues terminal-generated reply bytes, which are not human activity.
    fn send_automatic(&self, bytes: &[u8]) -> Result<AutomaticOutcome, InputError>;
    /// Asks for a new grid size.
    fn resize(&self, cols: u16, rows: u16) -> Result<ResizeOutcome, InputError>;
    /// Tells the backend whether the client's view has focus.
    fn set_focus(&self, focused: bool) -> Result<(), InputError>;
    /// Asks to own the terminal's size. Backends without an explicit size owner keep the default, which says so.
    ///
    /// * `claim` - whether to take the size at once or wait in line for it.
    fn claim_size(&self, claim: SizeClaim) -> Result<OwnershipOutcome, InputError> {
        let _ = claim;
        Ok(OwnershipOutcome::Unsupported)
    }
    /// Gives up this attachment's claim on the terminal's size. A backend without an owner of the size keeps the
    /// default, which says so.
    fn release_size(&self) -> Result<OwnershipOutcome, InputError> {
        Ok(OwnershipOutcome::Unsupported)
    }
    /// Sends new display facts.
    fn set_display_facts(&self, facts: &DisplayFacts) -> Result<(), InputError>;
    /// Reports that this many bytes of output were processed (decision D12).
    fn acknowledge(&self, bytes: usize);
    /// Output bytes received and not yet acknowledged.
    fn in_flight(&self) -> usize;
    /// Ends the attachment from this side. Doing it twice does nothing.
    fn detach(&self);
}

/// The generation of the next attachment, for the whole process and every backend. A number that never repeats lets
/// a client tell an old stream from a new one even when the same terminal is attached again.
// Only the backend adapters call it; a build without any adapter feature has no caller.
#[cfg_attr(not(any(feature = "herdr", feature = "rex")), allow(dead_code))]
pub(crate) fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// What the clones of one handle share.
struct HandleInner {
    /// The adapter's side.
    control: Box<dyn AttachmentControl>,
    /// Whether this attachment may change the terminal.
    mode: AttachMode,
    /// The attachment's generation.
    generation: u64,
    /// Automatic replies queued.
    automatic_queued: AtomicU64,
    /// Automatic replies dropped on purpose.
    automatic_suppressed: AtomicU64,
    /// Inputs refused with `Full` or `Unsupported`.
    inputs_rejected: AtomicU64,
}

/// The sending side of an attachment. Cheap to clone and usable from any thread; every producer shares the one
/// ordered input queue of the attachment (design section 6.3).
///
/// A handle never keeps the stream open: when the [`Attachment`] is dropped the stream is detached and every call
/// of a handle fails with `Ended`.
// TEST:herdr_attach[an_observer_changes_nothing]
#[derive(Clone)]
pub struct AttachmentHandle {
    /// The shared state.
    inner: Arc<HandleInner>,
}

impl AttachmentHandle {
    /// The attachment's generation: a number that rises with every attachment, so a client can tell an old reply
    /// from a new one.
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// Whether this attachment may change the terminal.
    pub fn mode(&self) -> AttachMode {
        self.inner.mode
    }

    /// Counts a refused input.
    ///
    /// * `result` - the result of a call.
    ///
    /// Returns the result unchanged, after counting `Full` and `Unsupported` failures.
    fn count<T>(&self, result: Result<T, InputError>) -> Result<T, InputError> {
        if matches!(
            result,
            Err(InputError::Full) | Err(InputError::Unsupported(_))
        ) {
            self.inner.inputs_rejected.fetch_add(1, Ordering::Relaxed);
        }
        result
    }

    /// The refusal every call that could change the terminal gets on an observer.
    fn observer_refusal() -> InputError {
        InputError::Unsupported("this attachment only observes".into())
    }

    /// Queues one input as a whole.
    ///
    /// Acceptance is not completion (decision D15): the input is written later, and a failure after acceptance
    /// arrives as `StreamItem::InputFailed` with the ticket returned here.
    ///
    /// * `input` - the bytes or the pasted text.
    ///
    /// Returns the ticket. `Full` and `Unsupported` mean nothing was sent; an observer always gets `Unsupported`.
    pub fn send(&self, input: Input) -> Result<Ticket, InputError> {
        if self.inner.mode == AttachMode::Observe {
            return self.count(Err(Self::observer_refusal()));
        }
        self.count(self.inner.control.send(input))
    }

    /// Queues terminal-generated reply bytes (answers to a program's queries), which are not typing. The caller
    /// calls this on purpose; the library never guesses from the bytes.
    ///
    /// * `bytes` - the reply bytes.
    ///
    /// Returns `Queued`, or `Suppressed` when the library dropped them on purpose (an observer never answers).
    /// A full queue is an error the caller counts; replies are never replayed after a reattach.
    pub fn send_automatic(&self, bytes: &[u8]) -> Result<AutomaticOutcome, InputError> {
        if self.inner.mode == AttachMode::Observe {
            self.inner
                .automatic_suppressed
                .fetch_add(1, Ordering::Relaxed);
            return Ok(AutomaticOutcome::Suppressed);
        }
        let result = self.count(self.inner.control.send_automatic(bytes));
        match &result {
            Ok(AutomaticOutcome::Queued) => {
                self.inner.automatic_queued.fetch_add(1, Ordering::Relaxed);
            }
            Ok(AutomaticOutcome::Suppressed) => {
                self.inner
                    .automatic_suppressed
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {}
        }
        result
    }

    /// Asks for a new grid size. Never promises an effective-size change: that arrives as `StreamItem::Resize`.
    ///
    /// * `cols` - columns, above zero.
    /// * `rows` - rows, above zero.
    ///
    /// Returns what the request led to; an observer gets `Unsupported`.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<ResizeOutcome, InputError> {
        if self.inner.mode == AttachMode::Observe {
            return Ok(ResizeOutcome::Unsupported);
        }
        if cols == 0 || rows == 0 {
            return self.count(Err(InputError::Unsupported(
                "a size needs columns and rows above zero".into(),
            )));
        }
        self.count(self.inner.control.resize(cols, rows))
    }

    /// Tells the backend whether the client's view has focus. An observer is refused with `Unsupported`.
    ///
    /// It never takes the size from another client of a backend with an explicit owner of it: under `size_control`
    /// (dogr-backend counts a gained focus as a claim) nothing is sent while another client has the size. herdr-core
    /// has no owner to ask, so there a gained focus still gives this client the size.
    ///
    /// * `focused` - whether the view has focus.
    pub fn set_focus(&self, focused: bool) -> Result<(), InputError> {
        if self.inner.mode == AttachMode::Observe {
            return self.count(Err(Self::observer_refusal()));
        }
        self.count(self.inner.control.set_focus(focused))
    }

    /// Asks to own the terminal's size, so that the terminal follows this client's size (Rex and backends with
    /// `size_control` such as `dogr-backend`; `herdr-core` has no owner to claim). Focus never takes the size by
    /// itself: taking it is this explicit call.
    ///
    /// The call is queued in order with the input and the resizes before it, and the answer does not say who owns
    /// the size afterwards: read `Pane.size_owner` or wait for a `Resize` item.
    ///
    /// * `claim` - whether to take the size at once or wait in line for it.
    ///
    /// Returns `Accepted` when it was queued, `NotOwner` for a `Request` that cannot wait in line (dogr-backend while
    /// another client has the size), or `Unsupported` for an observer and for a backend with no owner of the size; the
    /// attachment's own failures are errors.
    // TEST:rex_data[a_size_claim_is_an_ordered_call, an_observer_cannot_claim_the_size]
    pub fn claim_size(&self, claim: SizeClaim) -> Result<OwnershipOutcome, InputError> {
        if self.inner.mode == AttachMode::Observe {
            return Ok(OwnershipOutcome::Unsupported);
        }
        self.count(self.inner.control.claim_size(claim))
    }

    /// Gives up this attachment's claim on the terminal's size. The size then passes to the next client in line, or
    /// to nobody. A client that closes its view calls this, so that the terminal does not keep a size nobody looks at.
    ///
    /// Returns `Accepted` when it was queued, or `Unsupported` for an observer and for a backend with no owner of
    /// the size.
    // TEST:rex_data[a_size_claim_is_an_ordered_call, an_observer_cannot_claim_the_size]
    pub fn release_size(&self) -> Result<OwnershipOutcome, InputError> {
        if self.inner.mode == AttachMode::Observe {
            return Ok(OwnershipOutcome::Unsupported);
        }
        self.count(self.inner.control.release_size())
    }

    /// Sends new display facts (colors, cell size in pixels).
    ///
    /// * `facts` - what the client's terminal looks like now.
    pub fn set_display_facts(&self, facts: &DisplayFacts) -> Result<(), InputError> {
        self.count(self.inner.control.set_display_facts(facts))
    }

    /// Reports that `bytes` of output were processed, so the same amount of credit goes back (decision D12). With
    /// `AckMode::OnTake` the stream does this by itself and a call is not needed.
    ///
    /// * `bytes` - how many bytes were processed.
    pub fn acknowledge(&self, bytes: usize) {
        self.inner.control.acknowledge(bytes);
    }

    /// Output bytes received and not yet acknowledged.
    pub fn in_flight(&self) -> usize {
        self.inner.control.in_flight()
    }

    /// Ends the attachment from this side. The stream then ends with `Ended(Detached)`.
    pub fn detach(&self) {
        self.inner.control.detach();
    }

    /// How much input this attachment has seen so far.
    pub fn counters(&self) -> AttachmentCounters {
        AttachmentCounters {
            automatic_queued: self.inner.automatic_queued.load(Ordering::Relaxed),
            automatic_suppressed: self.inner.automatic_suppressed.load(Ordering::Relaxed),
            inputs_rejected: self.inner.inputs_rejected.load(Ordering::Relaxed),
        }
    }
}

/// One terminal's stream for one consumer: its ordered items and, through [`Attachment::handle`], its input.
/// Dropping it detaches.
// TEST:herdr_attach[output_resize_and_the_end_arrive_in_order, dropping_the_attachment_detaches]
pub struct Attachment {
    /// The sending side.
    handle: AttachmentHandle,
    /// Where the items come from.
    source: Box<dyn ItemSource>,
    /// What the backend confirmed for this attachment alone (scope `Attachment`).
    capabilities: Vec<Capability>,
}

impl Attachment {
    /// Builds an attachment from an adapter's two halves.
    ///
    /// * `generation` - the generation number of this attachment.
    /// * `mode` - whether it may change the terminal.
    /// * `capabilities` - what the backend confirmed for this attachment.
    /// * `source` - where the items come from.
    /// * `control` - what the adapter does with its calls.
    // Only the backend adapters build attachments; a build without any adapter feature has no caller.
    #[cfg_attr(not(any(feature = "herdr", feature = "rex")), allow(dead_code))]
    pub(crate) fn new(
        generation: u64,
        mode: AttachMode,
        capabilities: Vec<Capability>,
        source: Box<dyn ItemSource>,
        control: Box<dyn AttachmentControl>,
    ) -> Attachment {
        Attachment {
            handle: AttachmentHandle {
                inner: Arc::new(HandleInner {
                    control,
                    mode,
                    generation,
                    automatic_queued: AtomicU64::new(0),
                    automatic_suppressed: AtomicU64::new(0),
                    inputs_rejected: AtomicU64::new(0),
                }),
            },
            source,
            capabilities,
        }
    }

    /// The sending side; clone it to send input from another thread.
    pub fn handle(&self) -> &AttachmentHandle {
        &self.handle
    }

    /// The generation of this attachment. A new initial state always means a new attachment with a higher number;
    /// the client resets its terminal state when it opens one.
    pub fn generation(&self) -> u64 {
        self.handle.generation()
    }

    /// What the backend confirmed for this attachment alone (automatic replies, resize notifications). They are
    /// withdrawn when the attachment ends.
    pub fn capabilities(&self) -> &[Capability] {
        &self.capabilities
    }

    /// Waits for the next item.
    ///
    /// * `timeout` - the longest wait.
    ///
    /// Returns the item, `Err(Timeout)` when none came, or `Err(Disconnected)` after the `Ended` item was taken.
    pub fn recv_timeout(&mut self, timeout: Duration) -> Result<StreamItem, RecvTimeoutError> {
        self.source.recv_timeout(timeout)
    }

    /// Takes the next item if there is one.
    ///
    /// Returns the item, `Err(Empty)` when none is waiting, or `Err(Disconnected)` after the `Ended` item was taken.
    pub fn try_recv(&mut self) -> Result<StreamItem, TryRecvError> {
        self.source.try_recv()
    }

    /// Waits without a limit for the next item; `None` once the attachment is over and its `Ended` item was taken.
    pub fn recv(&mut self) -> Option<StreamItem> {
        loop {
            match self.source.recv_timeout(Duration::from_secs(3600)) {
                Ok(item) => return Some(item),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// A short text about how the stream ended that `EndReason` cannot hold, for logs. `None` when there is none.
    pub fn end_note(&self) -> Option<String> {
        self.source.end_note()
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        self.handle.detach();
    }
}
