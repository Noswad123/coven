//! Private live-selection latches. No wire constructor or production enrollment.
use super::*;
use std::{cell::Cell, rc::Rc};

pub(super) struct ReleaseAuthority {
    generation: Cell<u64>,
    clock: Clock,
}
enum Clock {
    System,
    #[cfg(test)]
    Controlled(Rc<Cell<u64>>),
    #[cfg(test)]
    ControlledHook {
        clock: Rc<Cell<u64>>,
        before_sample: Box<dyn Fn()>,
        samples: Rc<std::cell::RefCell<Vec<u64>>>,
    },
}
pub(super) struct ReleaseSnapshot {
    authority: Rc<ReleaseAuthority>,
    generation: u64,
}
impl ReleaseAuthority {
    #[cfg(test)]
    pub(super) fn controlled_with_sample_hook(
        clock: Rc<Cell<u64>>,
        before_sample: Box<dyn Fn()>,
        samples: Rc<std::cell::RefCell<Vec<u64>>>,
    ) -> Rc<Self> {
        Rc::new(Self {
            generation: Cell::new(1),
            clock: Clock::ControlledHook {
                clock,
                before_sample,
                samples,
            },
        })
    }
    #[cfg(test)]
    pub(super) fn controlled(clock: Rc<Cell<u64>>) -> Rc<Self> {
        Rc::new(Self {
            generation: Cell::new(1),
            clock: Clock::Controlled(clock),
        })
    }
    /// Host selection/revocation must close this latch synchronously, before
    /// callbacks return or storage awaits. Closed selections are never renewed.
    pub(super) fn invalidate(&self) {
        self.generation.set(0);
    }
    pub(super) fn snapshot(self: &Rc<Self>) -> Result<ReleaseSnapshot> {
        require(self.generation.get() != 0, "owner_unavailable")?;
        Ok(ReleaseSnapshot {
            authority: self.clone(),
            generation: self.generation.get(),
        })
    }
}
impl ReleaseSnapshot {
    /// Pure release check: no host callback, source lookup, or grant refresh.
    pub(super) fn check(&self) -> Result<u64> {
        require(
            self.generation != 0 && self.authority.generation.get() == self.generation,
            "owner_unavailable",
        )?;
        let now = match &self.authority.clock {
            Clock::System => std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| crate::Error("native_reporting_clock"))?
                .as_millis()
                .try_into()
                .map_err(|_| crate::Error("native_reporting_clock"))?,
            #[cfg(test)]
            Clock::Controlled(clock) => clock.get(),
            #[cfg(test)]
            Clock::ControlledHook {
                clock,
                before_sample,
                samples,
            } => {
                before_sample();
                let now = clock.get();
                samples.borrow_mut().push(now);
                now
            }
        };
        require(now <= SAFE, "native_reporting_clock")?;
        Ok(now)
    }
}
