//! Passive access to one session's latchd.
//!
//! This is the only place the watchdog talks to the kernel, and it can send
//! exactly three requests: `Stat`, a text `Snapshot` with zero scrollback,
//! and `Subscribe`. Nothing here can attach, resize, write, press keys,
//! paste, submit, signal or kill: those requests are not constructible
//! through [`Passive`]. Every exchange has its own deadline
//! ([`REQUEST_TIMEOUT`]); a request that misses it is reported, never
//! retried in a loop.

use std::path::{Path, PathBuf};
use std::time::Duration;

use latchd::client::{Client, ClientError, Subscription};
use latchd::protocol::{Event, Request, SnapshotFormat, Stat};

/// Deadline for every kernel request the watchdog makes.
pub const REQUEST_TIMEOUT: Duration = Duration::from_millis(250);

/// The requests the watchdog may send.
#[derive(Clone, Copy)]
enum Passive {
    Stat,
    ScreenText,
}

impl Passive {
    fn request(self) -> Request {
        match self {
            Passive::Stat => Request::Stat,
            Passive::ScreenText => Request::Snapshot {
                format: SnapshotFormat::Text,
                scrollback_lines: 0,
            },
        }
    }
}

/// Why a kernel exchange failed.
#[derive(Debug)]
pub(crate) enum KernelFailure {
    /// The socket could not be reached: the daemon is gone or not ready.
    Unreachable,
    /// The daemon did not answer within the deadline, or the connection
    /// broke mid-exchange.
    Lost,
    /// The daemon answered with an error or an unexpected reply.
    Refused,
}

impl From<ClientError> for KernelFailure {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Connect(_) => KernelFailure::Unreachable,
            ClientError::Io(_) | ClientError::Closed => KernelFailure::Lost,
            ClientError::Kernel(_) => KernelFailure::Refused,
        }
    }
}

/// One session's daemon, spoken to passively.
pub(crate) struct PassiveKernel {
    socket: PathBuf,
    timeout: Duration,
    control: Option<Client>,
}

impl PassiveKernel {
    pub(crate) fn new(socket: &Path, timeout: Duration) -> Self {
        Self {
            socket: socket.to_owned(),
            timeout,
            control: None,
        }
    }

    fn call(&mut self, request: Passive) -> Result<latchd::protocol::Reply, KernelFailure> {
        if self.control.is_none() {
            self.control = Some(Client::connect_with_timeout(&self.socket, self.timeout)?);
        }
        let client = self.control.as_mut().expect("control connection installed");
        let result = client.call(&request.request());
        if result.is_err() {
            // A connection that missed a deadline may still deliver the late
            // reply; never read it as the answer to the next request.
            self.control = None;
        }
        Ok(result?)
    }

    /// Live facts.
    pub(crate) fn stat(&mut self) -> Result<Stat, KernelFailure> {
        self.call(Passive::Stat)?.stat.ok_or(KernelFailure::Refused)
    }

    /// The visible rows as text, one line per row, no scrollback.
    pub(crate) fn screen_text(&mut self) -> Result<String, KernelFailure> {
        self.call(Passive::ScreenText)?
            .text
            .ok_or(KernelFailure::Refused)
    }

    /// Opens the event stream.
    pub(crate) fn subscribe(&self) -> Result<Events, KernelFailure> {
        let client = Client::connect_with_timeout(&self.socket, self.timeout)?;
        Ok(Events {
            subscription: client.subscribe()?,
        })
    }

    /// Drops the persistent control connection.
    pub(crate) fn reset(&mut self) {
        self.control = None;
    }
}

/// A session's event stream.
pub(crate) struct Events {
    subscription: Subscription,
}

impl Events {
    /// The next event, `Ok(None)` when `wait` passed without one.
    pub(crate) fn next(&mut self, wait: Duration) -> Result<Option<Event>, KernelFailure> {
        Ok(self
            .subscription
            .recv_timeout(wait.max(Duration::from_millis(1)))?)
    }
}
