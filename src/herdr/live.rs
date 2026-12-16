//! A herdr-core connection as a [`Live`]: the six calls both backends share, made on one [`Connection`].

use std::time::Duration;

use crate::attachment::Attachment;
use crate::cancel::CallOptions;
use crate::error::{Error, ErrorKind};
use crate::live::{Live, Route, StartOptions, StartSupport, Terminal};
use crate::model::{BackendKind, ConnectionId, Origin, ScopedMachineId, Size};
use crate::services::{RunOptions, TerminalAdmin};
use crate::stream::AttachOptions;
use crate::watch::WorldWatch;

use super::connection::Connection;
use super::watch::{Watch, WatchConfig};

/// A herdr-core connection that can be used through [`Live`].
// TEST:live_start[a_terminal_started_by_a_live_connection_is_attached_and_stopped]
pub struct HerdrLive {
    /// The connection.
    connection: Connection,
    /// The id the connection's worlds carry.
    id: ConnectionId,
    /// The machine the core runs on; terminals start there unless a start names another.
    host: ScopedMachineId,
    /// How the connection was reached.
    route: Route,
    /// What to run when the connection is closed, for whatever the connection runs over (an `ssh` forward): see
    /// [`HerdrLive::with_cleanup`].
    cleanup: Option<Box<dyn Fn() + Send + Sync>>,
}

impl HerdrLive {
    /// Wraps a connection and finds the machine the core runs on.
    ///
    /// The machine's id is only known from the world, so one watch is started and dropped again.
    ///
    /// # Parameters
    /// - `connection`: an open connection; this value owns it from now on.
    /// - `id`: the id the connection's worlds carry.
    /// - `route`: how the connection was reached.
    /// - `wait`: how long to wait for the first world.
    ///
    /// # Errors
    /// The errors of starting a watch, and `NotFound` when the core reports no machine of its own.
    pub fn new(
        connection: Connection,
        id: ConnectionId,
        route: Route,
        wait: Duration,
    ) -> Result<HerdrLive, Error> {
        let watch = Watch::start(&connection, WatchConfig::new(id.clone(), 1))?;
        let world = watch
            .wait_newer(None, wait)
            .unwrap_or_else(|| watch.world());
        let host = world
            .machines
            .iter()
            .find(|m| m.origin == Origin::Host)
            .map(|m| m.id.clone())
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::NotFound,
                    "the core reports no machine of its own",
                )
            })?;
        drop(watch);
        Ok(HerdrLive::with_host(connection, id, host, route))
    }

    /// Wraps a connection whose machine is already known (a caller that has read the world has it).
    ///
    /// # Parameters
    /// - `connection`: an open connection; this value owns it from now on.
    /// - `id`: the id the connection's worlds carry.
    /// - `host`: the machine the core runs on.
    /// - `route`: how the connection was reached.
    pub fn with_host(
        connection: Connection,
        id: ConnectionId,
        host: ScopedMachineId,
        route: Route,
    ) -> HerdrLive {
        HerdrLive {
            connection,
            id,
            host,
            route,
            cleanup: None,
        }
    }

    /// Sets what runs after the connection is closed, and keeps what it captured alive for as long as this value
    /// lives. A connection that runs over something the caller made (an `ssh` forward) hands that something in, so
    /// that closing the connection also ends it and dropping this value cannot leave it behind.
    ///
    /// # Parameters
    /// - `cleanup`: called after every [`Live::close`], so it must be safe to call more than once.
    // TEST:live_start[a_cleanup_runs_when_the_connection_is_closed]
    pub fn with_cleanup(mut self, cleanup: Box<dyn Fn() + Send + Sync>) -> HerdrLive {
        self.cleanup = Some(cleanup);
        self
    }

    /// The connection underneath, for the calls that only herdr-core has (machines, documents, files).
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// The machine the core runs on.
    pub fn host(&self) -> &ScopedMachineId {
        &self.host
    }

    /// The id the connection's worlds carry.
    pub(super) fn connection_id(&self) -> &ConnectionId {
        &self.id
    }
}

impl Live for HerdrLive {
    fn kind(&self) -> BackendKind {
        // The label the connection was opened as: herdr-core, or dogr-backend over the same adapter (D58).
        self.connection.kind()
    }

    fn route(&self) -> Route {
        self.route
    }

    fn watch(&self, epoch: u64) -> Result<Box<dyn WorldWatch>, Error> {
        let config = WatchConfig::new(self.id.clone(), epoch);
        Ok(Box::new(Watch::start(&self.connection, config)?))
    }

    fn start_support(&self) -> StartSupport {
        // herdr-core's `terminal.run` takes every field.
        StartSupport::ALL
    }

    fn start(&self, options: &StartOptions, call: CallOptions) -> Result<Terminal, Error> {
        let target = options.machine.clone().unwrap_or_else(|| self.host.clone());
        let mut run = RunOptions::shell(target);
        run.argv = options.argv.clone();
        run.cwd = options.cwd.clone();
        run.labels = options.labels.clone();
        run.size = options.size;
        run.env = options.env.clone();
        run.keep = options.keep;
        Ok(Terminal::Herdr(self.connection.run(&run, call)?))
    }

    fn attach(
        &self,
        terminal: &Terminal,
        size: Size,
        options: &AttachOptions,
        call: CallOptions,
    ) -> Result<Attachment, Error> {
        let Terminal::Herdr(pane) = terminal else {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "not a herdr-core terminal",
            ));
        };
        self.connection.attach(pane, size, options, call)
    }

    fn stop(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error> {
        let Terminal::Herdr(pane) = terminal else {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "not a herdr-core terminal",
            ));
        };
        self.connection.kill(pane, call)
    }

    fn close(&self) {
        self.connection.close();
        if let Some(cleanup) = &self.cleanup {
            cleanup();
        }
    }
}
