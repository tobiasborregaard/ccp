use super::super::util;

pub struct Config {
    pub url: String,
}

pub struct Client {
    cfg: Config,
}

impl Client {
    /// Makes a client.
    pub fn new(cfg: Config) -> Self {
        Client { cfg }
    }

    fn secret(&self) -> usize {
        util::helper(&self.cfg.url)
    }
}

pub trait Send {
    fn send(&self, body: &[u8]) -> bool;
}

impl Send for Client {
    fn send(&self, _body: &[u8]) -> bool {
        self.secret() > 0
    }
}
