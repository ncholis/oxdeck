use thiserror::Error;

/// Runtime state is never persisted across deck sessions.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum AppLifecycleState {
    /// No owned process remains.
    #[default]
    Stopped,
    /// Running in the foreground workspace.
    Active,
    /// Running in the background.
    Background,
    /// Execution suspended.
    Frozen,
    /// Suspended with memory trimmed.
    Reclaimed,
}

/// The requested change is not an edge of the lifecycle graph.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid lifecycle transition from {0:?} to {1:?}")]
pub struct InvalidTransition(pub AppLifecycleState, pub AppLifecycleState);

impl AppLifecycleState {
    /// Commit a legal transition, leaving the old state intact on failure.
    pub fn transition(&mut self, next: Self) -> Result<(), InvalidTransition> {
        use AppLifecycleState::*;
        let allowed = match *self {
            Stopped => next == Active,
            Active => matches!(next, Background | Stopped),
            Background => matches!(next, Active | Frozen | Stopped),
            Frozen => matches!(next, Active | Background | Reclaimed | Stopped),
            Reclaimed => matches!(next, Active | Background | Stopped),
        };
        if !allowed {
            return Err(InvalidTransition(*self, next));
        }
        *self = next;
        Ok(())
    }
}

/// Measurements aggregated across one process container.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct TelemetrySnapshot {
    /// Resident memory in bytes.
    pub ram_bytes: u64,
    /// CPU usage over the sampling interval.
    pub cpu_percent: f32,
    /// Number of live processes.
    pub process_count: u32,
    /// Whether an audio stream is playing.
    pub is_audio_active: bool,
}

#[cfg(test)]
mod tests {
    use super::AppLifecycleState::*;

    #[test]
    fn reclaim_requires_freeze_and_failed_changes_are_atomic()
    -> Result<(), super::InvalidTransition> {
        let mut state = Stopped;
        assert!(state.transition(Frozen).is_err());
        state.transition(Active)?;
        assert!(state.transition(Frozen).is_err());
        state.transition(Background)?;
        assert!(state.transition(Reclaimed).is_err());
        state.transition(Frozen)?;
        state.transition(Reclaimed)?;
        state.transition(Active)?;
        state.transition(Stopped)?;
        Ok(())
    }
}
