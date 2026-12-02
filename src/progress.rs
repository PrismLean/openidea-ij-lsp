//! Keeping a long command alive.
//!
//! A command call has a few seconds of wall clock; the host lets it run much
//! longer while a task is open, and every report or cancellation check renews
//! that budget. So every wait loop has to keep talking, not sleep once until the
//! work is done.

use openidea_plugin::{host, Task};

pub struct Progress {
    task: Option<Task>,
}

impl Progress {
    pub fn begin(title: &str) -> Self {
        Self { task: host::begin_task(title, true).into() }
    }

    /// Renews the budget and says what is happening now.
    pub fn note(&mut self, message: &str) {
        if let Some(task) = &self.task {
            task.report(0, None, Some(message));
        }
    }

    /// A step of a known sequence.
    pub fn phase(&mut self, done: u32, total: u32, message: &str) {
        if let Some(task) = &self.task {
            task.report(done, Some(total), Some(message));
        }
    }

    pub fn cancelled(&self) -> bool {
        self.task.as_ref().is_some_and(Task::is_cancelled)
    }
}
