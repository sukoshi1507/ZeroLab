//! `tcp` widget: open a TCP connection to host:port and time it (no HTTP involved).
use crate::http::Http;
use crate::widget::{Health, Widget, WidgetState};
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

pub struct TcpCheck {
    pub name: String,
    pub host: String,
    pub port: u16,
}

impl TcpCheck {
    pub const TIMEOUT: Duration = Duration::from_secs(6);
}

impl Widget for TcpCheck {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, _http: &dyn Http) -> WidgetState {
        let start = Instant::now();
        let deadline = start + Self::TIMEOUT;
        let addrs = match (self.host.as_str(), self.port).to_socket_addrs() {
            Ok(it) => it.collect::<Vec<_>>(),
            Err(e) => return WidgetState::down(format!("resolve {}: {e}", self.host)),
        };
        if addrs.is_empty() {
            return WidgetState::down(format!("resolve {}: no address", self.host));
        }

        let mut last_err = None;
        for addr in addrs {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match TcpStream::connect_timeout(&addr, remaining) {
                Ok(stream) => {
                    drop(stream);
                    return WidgetState {
                        health: Health::Ok,
                        main: format!("{} ms", start.elapsed().as_millis()),
                        detail: format!("{}:{} open", self.host, self.port),
                        lines: Vec::new(),
                    };
                }
                Err(e) => last_err = Some(e),
            }
        }

        let why = match last_err {
            Some(e) if e.kind() == ErrorKind::TimedOut => format!("timeout ({} s)", Self::TIMEOUT.as_secs()),
            Some(e) => e.to_string(),
            None => format!("timeout ({} s)", Self::TIMEOUT.as_secs()),
        };
        WidgetState::down(why)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Fake;
    use std::net::TcpListener;

    #[test]
    fn open_port_is_ok_and_timed() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let acceptor = std::thread::spawn(move || {
            let _ = listener.accept();
        });
        let mut w = TcpCheck { name: "ssh".into(), host: "127.0.0.1".into(), port };
        let st = w.fetch(&Fake(vec![]));
        acceptor.join().expect("accept thread");
        assert_eq!(st.health, Health::Ok);
        assert!(st.main.ends_with(" ms"), "{}", st.main);
        assert_eq!(st.detail, format!("127.0.0.1:{port} open"));
        assert!(st.lines.is_empty());
        assert_eq!(w.name(), "ssh");
    }

    #[test]
    fn closed_port_is_down() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        let mut w = TcpCheck { name: "ssh".into(), host: "127.0.0.1".into(), port };
        let st = w.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert!(!st.detail.is_empty());
    }

    #[test]
    fn timeout_is_six_seconds() {
        assert_eq!(TcpCheck::TIMEOUT, Duration::from_secs(6));
    }
}
