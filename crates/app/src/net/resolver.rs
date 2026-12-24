//! `getaddrinfo` off the runtime's blocking pool, which database reads share, and within a deadline.
//! A lookup can't be interrupted: it keeps its thread and its slot until the name servers answer or
//! the system gives up, however long ago its caller stopped waiting.

use std::io;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Semaphore, oneshot};

use super::{BoxFuture, Resolver};

/// How long a caller waits for a lookup, including for a slot.
const LOOKUP_DEADLINE: Duration = Duration::from_secs(10);

/// The most lookups at once for [`super::Network::system`] and [`super::Network::for_links`].
pub(super) const LOOKUPS: usize = 64;
pub(super) const LINK_LOOKUPS: usize = 32;

type Lookup = Arc<dyn Fn(&str) -> io::Result<Vec<IpAddr>> + Send + Sync>;

pub struct SystemResolver {
    slots: Arc<Semaphore>,
    lookup: Lookup,
}

impl SystemResolver {
    pub(super) fn new(slots: usize) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(slots)),
            lookup: Arc::new(|host| Ok((host, 0).to_socket_addrs()?.map(|a| a.ip()).collect())),
        }
    }

    async fn run(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        let slot = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(io::Error::other)?;
        let (answer, answered) = oneshot::channel();
        let (lookup, host) = (self.lookup.clone(), host.to_string());
        std::thread::Builder::new()
            .name("name-lookup".into())
            .spawn(move || {
                let addresses = lookup(&host);
                drop(slot);
                let _ = answer.send(addresses);
            })?;
        answered.await.map_err(io::Error::other)?
    }
}

impl Resolver for SystemResolver {
    fn lookup<'a>(&'a self, host: &'a str) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            if let Ok(ip) = host.parse() {
                return Ok(vec![ip]);
            }
            tokio::time::timeout(LOOKUP_DEADLINE, self.run(host))
                .await
                .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, mpsc};

    use super::*;

    /// Lookups that don't answer until the returned sender does.
    fn stalled(slots: usize) -> (SystemResolver, mpsc::Sender<IpAddr>) {
        let (answer, answers) = mpsc::channel();
        let answers = Mutex::new(answers);
        let resolver = SystemResolver {
            lookup: Arc::new(move |_| {
                let answer = answers.lock().unwrap().recv();
                answer.map(|ip| vec![ip]).map_err(io::Error::other)
            }),
            ..SystemResolver::new(slots)
        };
        (resolver, answer)
    }

    #[tokio::test(start_paused = true)]
    async fn a_lookup_has_a_deadline_and_keeps_its_slot_until_it_ends() {
        let (resolver, answer) = stalled(1);
        // The second one waits for the slot, which counts against its deadline too.
        for host in ["slow.example", "next.example"] {
            // Virtual time: far longer than any limit.
            let looked_up = tokio::time::timeout(Duration::from_secs(3600), resolver.lookup(host))
                .await
                .expect("the lookup has a deadline");
            assert_eq!(looked_up.unwrap_err().kind(), io::ErrorKind::TimedOut);
            assert_eq!(resolver.slots.available_permits(), 0);
        }

        answer.send("93.184.216.34".parse().unwrap()).unwrap();
        let _freed = resolver.slots.acquire().await.unwrap();
    }

    #[test]
    fn slow_lookups_leave_the_blocking_pool_free() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let (resolver, answer) = stalled(4);
        let ip: IpAddr = "93.184.216.34".parse().unwrap();
        runtime.block_on(crate::test_support::wait("a read during a lookup", async {
            let read = async {
                tokio::task::spawn_blocking(|| ()).await.unwrap();
                answer.send(ip).unwrap();
            };
            let (addresses, ()) = tokio::join!(resolver.lookup("slow.example"), read);
            assert_eq!(addresses.unwrap(), [ip]);
        }));
    }

    #[tokio::test]
    async fn an_address_needs_no_lookup() {
        let (resolver, _answer) = stalled(0);
        assert_eq!(
            resolver.lookup("::1").await.unwrap(),
            ["::1".parse::<IpAddr>().unwrap()]
        );
    }
}
