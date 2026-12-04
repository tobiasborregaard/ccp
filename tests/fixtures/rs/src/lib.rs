pub mod net;
mod util;

use crate::net::client::{Client, Config as Cfg};

/// Starts everything.
/// More text.
#[inline]
pub fn start(cfg: Cfg) -> Client {
    // start mentioned in a comment
    let s = "start in a string";
    util::helper(s);
    Client::new(cfg)
}

pub const LIMITS: [u32; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12345678, ];

#[cfg(test)]
mod tests {
    #[test]
    fn it_starts() {}
}
