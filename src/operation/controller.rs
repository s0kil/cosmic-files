use atomic_float::AtomicF32;
use num_enum::{IntoPrimitive, TryFromPrimitive};
use std::sync::Arc;
use std::sync::atomic::{self, AtomicU16};
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, PartialEq, Eq, IntoPrimitive, TryFromPrimitive)]
#[repr(u16)]
pub enum ControllerState {
    Cancelled,
    Failed,
    Paused,
    Running,
    Completed,
}

#[derive(Debug)]
struct ControllerInner {
    operation_id: Option<u64>,
    state: AtomicU16,
    progress: AtomicF32,
    notify: Notify,
}

#[derive(Debug)]
pub struct Controller {
    primary: bool,
    inner: Arc<ControllerInner>,
}

impl Default for Controller {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Controller {
    fn new(operation_id: Option<u64>) -> Self {
        Self {
            primary: true,
            inner: Arc::new(ControllerInner {
                operation_id,
                state: AtomicU16::new(ControllerState::Running.into()),
                progress: AtomicF32::new(0.0),
                notify: Notify::new(),
            }),
        }
    }

    pub(crate) fn for_operation(id: u64) -> Self {
        Self::new(Some(id))
    }

    pub(super) fn operation_id(&self) -> Option<u64> {
        self.inner.operation_id
    }

    pub(super) async fn until_cancelled(&self) {
        loop {
            let notified = self.inner.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }

    pub async fn check(&self) -> Result<(), ControllerState> {
        loop {
            let notified = self.inner.notify.notified();
            match self.state() {
                ControllerState::Cancelled => return Err(ControllerState::Cancelled),
                ControllerState::Failed => return Err(ControllerState::Failed),
                ControllerState::Paused => (),
                ControllerState::Running | ControllerState::Completed => return Ok(()),
            }

            notified.await;
        }
    }

    pub fn progress(&self) -> f32 {
        self.inner.progress.load(atomic::Ordering::Relaxed)
    }

    pub fn set_progress(&self, progress: f32) {
        self.inner
            .progress
            .swap(progress, atomic::Ordering::Relaxed);
    }

    pub fn state(&self) -> ControllerState {
        ControllerState::try_from(self.inner.state.load(atomic::Ordering::Relaxed))
            .unwrap_or(ControllerState::Failed)
    }

    pub fn set_state(&self, state: ControllerState) {
        if self
            .inner
            .state
            .fetch_update(
                atomic::Ordering::Relaxed,
                atomic::Ordering::Relaxed,
                |current| {
                    matches!(
                        ControllerState::try_from(current),
                        Ok(ControllerState::Running | ControllerState::Paused)
                    )
                    .then_some(state.into())
                },
            )
            .is_ok()
        {
            self.inner.notify.notify_waiters();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self.state(), ControllerState::Cancelled)
    }

    pub fn cancel(&self) {
        self.set_state(ControllerState::Cancelled);
    }

    pub fn is_failed(&self) -> bool {
        matches!(self.state(), ControllerState::Failed)
    }

    pub fn is_paused(&self) -> bool {
        matches!(self.state(), ControllerState::Paused)
    }

    pub fn pause(&self) {
        self.transition(ControllerState::Running, ControllerState::Paused);
    }

    /// Returns when the state is paused.
    ///
    /// Use this to pause futures.
    pub async fn until_paused(&self) {
        loop {
            let notified = self.inner.notify.notified();
            if matches!(self.state(), ControllerState::Paused) {
                return;
            }

            notified.await;
        }
    }

    /// Returns when state is neither paused, cancelled, nor failed.
    ///
    /// Use this to resume futures.
    pub async fn until_unpaused(&self) {
        loop {
            let notified = self.inner.notify.notified();
            if !matches!(
                self.state(),
                ControllerState::Paused | ControllerState::Cancelled | ControllerState::Failed
            ) {
                return;
            }

            notified.await;
        }
    }

    #[cfg(feature = "gvfs")]
    pub(super) async fn until_not_running(&self) {
        loop {
            let notified = self.inner.notify.notified();
            if self.state() != ControllerState::Running {
                return;
            }

            notified.await;
        }
    }

    pub fn unpause(&self) {
        self.transition(ControllerState::Paused, ControllerState::Running);
    }

    fn transition(&self, from: ControllerState, to: ControllerState) {
        if self
            .inner
            .state
            .compare_exchange(
                from.into(),
                to.into(),
                atomic::Ordering::Relaxed,
                atomic::Ordering::Relaxed,
            )
            .is_ok()
        {
            self.inner.notify.notify_waiters();
        }
    }

    pub(super) fn finish(mut self, succeeded: bool) {
        if succeeded {
            self.set_state(ControllerState::Completed);
            if self.state() == ControllerState::Completed {
                self.set_progress(1.0);
            }
        } else {
            self.set_state(ControllerState::Failed);
        }
        self.primary = false;
    }
}

impl Clone for Controller {
    fn clone(&self) -> Self {
        Self {
            primary: false,
            inner: self.inner.clone(),
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        // Dropping the primary controller abandons any unfinished operation.
        if self.primary {
            self.cancel();
        }
    }
}
