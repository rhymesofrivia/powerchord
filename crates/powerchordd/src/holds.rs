//! Bookkeeping for `HoldProfile`, without any D-Bus or hardware access.

/// Limits keep one client from filling the shared table or the published property.
pub const MAX_HOLDS: usize = 64;
pub const MAX_HOLDS_PER_CLIENT: usize = 8;
pub const MAX_TEXT_BYTES: usize = 256;

pub const POWER_SAVER: &str = "power-saver";
pub const BALANCED: &str = "balanced";
pub const PERFORMANCE: &str = "performance";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    pub cookie: u32,
    /// `power-saver` or `performance`.
    pub profile: &'static str,
    pub reason: String,
    pub application_id: String,
    /// Unique bus name of the client. The bus never reuses these.
    pub owner: String,
    /// User who was allowed to place the hold, and must still be.
    pub uid: u32,
    /// Interface the client used, which is where it listens for `ProfileReleased`.
    pub interface: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
pub enum HoldError {
    InvalidProfile,
    TextTooLong,
    TooMany,
    NotFound,
    NotOwner,
}

#[derive(Debug, Default)]
pub struct HoldTable {
    holds: Vec<Hold>,
    last_cookie: u32,
}

impl HoldTable {
    pub fn holds(&self) -> &[Hold] {
        &self.holds
    }

    /// Adds a hold and returns its cookie, which is never 0 and never reused while live.
    pub fn add(
        &mut self,
        profile: &str,
        reason: String,
        application_id: String,
        (owner, uid): (String, u32),
        interface: &'static str,
    ) -> Result<u32, HoldError> {
        let profile = match profile {
            POWER_SAVER => POWER_SAVER,
            PERFORMANCE => PERFORMANCE,
            _ => return Err(HoldError::InvalidProfile),
        };
        if reason.len() > MAX_TEXT_BYTES || application_id.len() > MAX_TEXT_BYTES {
            return Err(HoldError::TextTooLong);
        }
        let own = self.holds.iter().filter(|hold| hold.owner == owner).count();
        if own >= MAX_HOLDS_PER_CLIENT || self.holds.len() >= MAX_HOLDS {
            return Err(HoldError::TooMany);
        }
        let mut cookie = self.last_cookie;
        loop {
            cookie = cookie.wrapping_add(1).max(1);
            if self.holds.iter().all(|hold| hold.cookie != cookie) {
                break;
            }
        }
        self.last_cookie = cookie;
        self.holds.push(Hold {
            cookie,
            profile,
            reason,
            application_id,
            owner,
            uid,
            interface,
        });
        Ok(cookie)
    }

    pub fn release(&mut self, cookie: u32, owner: &str) -> Result<Hold, HoldError> {
        let index = self
            .holds
            .iter()
            .position(|hold| hold.cookie == cookie)
            .ok_or(HoldError::NotFound)?;
        if self.holds[index].owner != owner {
            return Err(HoldError::NotOwner);
        }
        Ok(self.holds.remove(index))
    }

    /// Drops everything a disconnected client held. Returns whether anything changed.
    pub fn drop_owner(&mut self, owner: &str) -> bool {
        let before = self.holds.len();
        self.holds.retain(|hold| hold.owner != owner);
        self.holds.len() != before
    }

    /// Removes and returns the listed holds. Cookies of holds that have ended are ignored.
    pub fn revoke(&mut self, cookies: &[u32]) -> Vec<Hold> {
        let revoked = |hold: &Hold| cookies.contains(&hold.cookie);
        let (ended, kept) = std::mem::take(&mut self.holds).into_iter().partition(revoked);
        self.holds = kept;
        ended
    }

    pub fn take_all(&mut self) -> Vec<Hold> {
        std::mem::take(&mut self.holds)
    }

    /// Saving power wins when clients disagree, as documented for power-profiles-daemon.
    pub fn effective(&self) -> Option<&'static str> {
        let held = |profile: &str| self.holds.iter().any(|hold| hold.profile == profile);
        [POWER_SAVER, PERFORMANCE].into_iter().find(|profile| held(profile))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(table: &mut HoldTable, profile: &str, owner: &str) -> Result<u32, HoldError> {
        table.add(profile, "test".into(), "app".into(), (owner.into(), 1000), "iface")
    }

    #[test]
    fn only_the_two_extreme_profiles_can_be_held() {
        let mut table = HoldTable::default();
        assert_eq!(add(&mut table, BALANCED, ":1.1"), Err(HoldError::InvalidProfile));
        assert_eq!(add(&mut table, "turbo", ":1.1"), Err(HoldError::InvalidProfile));
        assert_eq!(add(&mut table, PERFORMANCE, ":1.1"), Ok(1));
    }

    #[test]
    fn power_saver_wins_until_released() {
        let mut table = HoldTable::default();
        add(&mut table, PERFORMANCE, ":1.1").unwrap();
        let saver = add(&mut table, POWER_SAVER, ":1.2").unwrap();
        add(&mut table, PERFORMANCE, ":1.3").unwrap();
        assert_eq!(table.effective(), Some(POWER_SAVER));
        table.release(saver, ":1.2").unwrap();
        assert_eq!(table.effective(), Some(PERFORMANCE));
        assert!(table.drop_owner(":1.1"));
        assert!(!table.drop_owner(":1.1"));
        assert!(table.drop_owner(":1.3"));
        assert_eq!(table.effective(), None);
    }

    #[test]
    fn only_the_holder_can_release() {
        let mut table = HoldTable::default();
        let cookie = add(&mut table, PERFORMANCE, ":1.1").unwrap();
        assert_eq!(table.release(cookie, ":1.2"), Err(HoldError::NotOwner));
        assert_eq!(table.release(cookie + 1, ":1.1"), Err(HoldError::NotFound));
        assert!(table.release(cookie, ":1.1").is_ok());
        assert_eq!(table.release(cookie, ":1.1"), Err(HoldError::NotFound));
    }

    #[test]
    fn counts_and_text_are_bounded() {
        let mut table = HoldTable::default();
        let long = "x".repeat(MAX_TEXT_BYTES + 1);
        let result = table.add(PERFORMANCE, long, String::new(), (":1.1".into(), 1000), "iface");
        assert_eq!(result, Err(HoldError::TextTooLong));
        for client in 0..MAX_HOLDS / MAX_HOLDS_PER_CLIENT {
            for _ in 0..MAX_HOLDS_PER_CLIENT {
                add(&mut table, PERFORMANCE, &format!(":1.{client}")).unwrap();
            }
            let extra = add(&mut table, PERFORMANCE, &format!(":1.{client}"));
            assert_eq!(extra, Err(HoldError::TooMany));
        }
        assert_eq!(add(&mut table, PERFORMANCE, ":1.999"), Err(HoldError::TooMany));
    }

    #[test]
    fn cookies_stay_unique_and_nonzero_after_wrapping() {
        let mut table = HoldTable::default();
        assert_eq!(add(&mut table, PERFORMANCE, ":1.1"), Ok(1));
        table.last_cookie = u32::MAX;
        assert_eq!(add(&mut table, PERFORMANCE, ":1.1"), Ok(2));
    }
}
