//! IPC 连接可复用。每次新会话另发随机编号，暂停只改变桌面代次。
#[derive(Default)]
pub struct Gate {
    session: Option<u64>,
    epoch: Option<u32>,
    approved: bool,
}

impl Gate {
    /// 仅第一次绑定新会话需要询问本地用户。
    pub fn start(&mut self, session: u64, epoch: u32) -> bool {
        let ask = self.session != Some(session);
        if ask {
            self.approved = false;
        }
        self.session = Some(session);
        self.epoch = Some(epoch);
        ask
    }
    pub fn consent(&mut self, session: u64) {
        if self.session == Some(session) {
            self.approved = true;
        }
    }
    pub fn pause(&mut self) {
        self.epoch = None;
    }
    pub fn stop(&mut self) {
        *self = Self::default();
    }
    pub fn allows(&self, session: u64, epoch: u32) -> bool {
        self.approved && self.session == Some(session) && self.epoch == Some(epoch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_and_capture_require_current_consent_and_epoch() {
        let mut gate = Gate::default();
        assert!(!gate.allows(1, 1));
        assert!(gate.start(1, 1));
        assert!(!gate.allows(1, 1));
        gate.consent(1);
        assert!(gate.allows(1, 1));
        gate.pause();
        assert!(!gate.allows(1, 1));
        assert!(!gate.start(1, 2));
        assert!(!gate.allows(1, 1));
        assert!(gate.allows(1, 2));
        gate.stop();
        assert!(!gate.allows(1, 2));
    }

    #[test]
    fn late_consent_cannot_approve_next_connection() {
        let mut gate = Gate::default();
        gate.start(23, 1);
        gate.stop();
        gate.start(24, 1);
        gate.consent(23);
        assert!(!gate.allows(24, 1));
        gate.consent(24);
        assert!(gate.allows(24, 1));
        assert!(!gate.allows(23, 1));
    }
}
