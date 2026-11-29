//! Tests: interleaving, simulated races, races over real loopback sockets,
//! and whole ureq agents.
//!
//! A "tarpit" is a loopback listener whose accept queue is full: the kernel
//! drops further SYNs, so a connect hangs exactly as on broken IPv6. Linux
//! only: Windows refuses instead. Tests with a closed port are unix only:
//! Windows retries a refused connect for about two seconds. The timing
//! bounds are generous for loaded machines.

use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::collections::HashSet;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ureq::Proxy;
use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::DefaultConnector;
use ureq::unversioned::transport::{ConnectProxyConnector, Connector, NextTimeout, SocksConnector};

use crate::connector::connect_tcp;
use crate::race::{interleave, race};
use crate::{ATTEMPT_DELAY, Eyeballs};

/// ureq's default chain over plain HTTP, with [`Eyeballs`] as its TCP step.
fn chain() -> impl Connector {
    ().chain(SocksConnector::default())
        .chain(ConnectProxyConnector::default())
        .chain(Eyeballs)
}

const MS: fn(u64) -> Duration = Duration::from_millis;

fn v4(last: u8, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, last)), port)
}

fn v6(last: u16, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, last)), port)
}

// ---------------------------------------------------------------- interleave

#[test]
fn interleave_empty_is_empty() {
    assert!(interleave(&[]).is_empty());
}

#[test]
fn interleave_alternates_from_the_first_family() {
    let (a6, b6, c6) = (v6(1, 1), v6(2, 2), v6(3, 3));
    let (a4, b4) = (v4(1, 1), v4(2, 2));
    assert_eq!(interleave(&[a6, b6, a4, b4]), [a6, a4, b6, b4]);
    assert_eq!(interleave(&[a4, a6, b6]), [a4, a6, b6]);
    assert_eq!(interleave(&[a4, b4, a6]), [a4, a6, b4]);
    assert_eq!(interleave(&[a6, b6, c6, a4]), [a6, a4, b6, c6]);
    assert_eq!(interleave(&[a6, b6, c6]), [a6, b6, c6]);
    assert_eq!(interleave(&[a4, b4]), [a4, b4]);
}

/// Every family pattern up to 10 addresses: a permutation that keeps each
/// family's order, starts with the input's first, and alternates until one
/// family runs out.
#[test]
fn interleave_exhaustive_patterns() {
    for len in 0..=10_u16 {
        for mask in 0..(1_u32 << len) {
            let input: Vec<SocketAddr> = (0..len)
                .map(|i| if mask & (1 << i) == 0 { v4(1, i) } else { v6(1, i) })
                .collect();
            let output = interleave(&input);

            let mut sorted_in = input.clone();
            let mut sorted_out = output.clone();
            sorted_in.sort();
            sorted_out.sort();
            assert_eq!(sorted_in, sorted_out, "permutation for {input:?}");
            assert_eq!(output.first(), input.first());

            for family in [true, false] {
                let pick = |list: &[SocketAddr]| -> Vec<SocketAddr> {
                    list.iter().copied().filter(|a| a.is_ipv6() == family).collect()
                };
                assert_eq!(pick(&input), pick(&output), "family order for {input:?}");
            }

            let sixes = input.iter().filter(|a| a.is_ipv6()).count();
            let alternating = 2 * sixes.min(input.len() - sixes);
            for pair in output[..alternating].windows(2) {
                assert_ne!(pair[0].is_ipv6(), pair[1].is_ipv6(), "alternation in {output:?}");
            }
        }
    }
}

// ------------------------------------------------------------ simulated race
//
// The fake connect reads its script from the address: port = latency in ms;
// last segment 1 = connects, 2 = refused, 3 = hangs for 30 s.

#[derive(Debug, Clone, Copy)]
struct Attempt {
    addr: SocketAddr,
    budget: Option<Duration>,
    at: Instant,
}

type Log = Mutex<Vec<Attempt>>;

fn fake(log: &'static Log, addr: SocketAddr, budget: Option<Duration>) -> io::Result<SocketAddr> {
    log.lock().expect("log").push(Attempt {
        addr,
        budget,
        at: Instant::now(),
    });
    let last = match addr.ip() {
        IpAddr::V4(ip) => u16::from(ip.octets()[3]),
        IpAddr::V6(ip) => ip.segments()[7],
    };
    match last {
        1 => {
            std::thread::sleep(MS(u64::from(addr.port())));
            Ok(addr)
        }
        2 => {
            std::thread::sleep(MS(u64::from(addr.port())));
            Err(io::ErrorKind::ConnectionRefused.into())
        }
        _ => {
            std::thread::sleep(Duration::from_secs(30));
            Err(io::ErrorKind::TimedOut.into())
        }
    }
}

fn ok(port: u16) -> SocketAddr {
    v4(1, port)
}
fn refused(port: u16) -> SocketAddr {
    v4(2, port)
}
fn hang() -> SocketAddr {
    v4(3, 0)
}

/// Runs a simulated race; returns the outcome, its elapsed time, and the
/// attempts in start order.
fn simulate(
    log: &'static Log,
    addrs: &[SocketAddr],
    deadline: Option<Duration>,
) -> (io::Result<SocketAddr>, Duration, Vec<Attempt>) {
    let start = Instant::now();
    let result = race(addrs, deadline.map(|d| start + d), ATTEMPT_DELAY, move |a, b| {
        fake(log, a, b)
    });
    let elapsed = start.elapsed();
    let attempts = log.lock().expect("log").clone();
    (result, elapsed, attempts)
}

fn within(elapsed: Duration, low: u64, high: u64) {
    assert!(
        elapsed >= MS(low) && elapsed <= MS(high),
        "elapsed {elapsed:?} not in {low}..={high} ms"
    );
}

#[test]
fn race_single_fast_address_wins_at_once() {
    static LOG: Log = Mutex::new(Vec::new());
    let (result, elapsed, attempts) = simulate(&LOG, &[ok(10)], Some(MS(3000)));
    assert_eq!(result.expect("connects"), ok(10));
    within(elapsed, 10, 150);
    assert_eq!(attempts.len(), 1);
}

#[test]
fn race_first_answer_before_the_delay_starts_no_second() {
    static LOG: Log = Mutex::new(Vec::new());
    let (result, elapsed, attempts) = simulate(&LOG, &[ok(100), ok(10)], Some(MS(3000)));
    assert_eq!(result.expect("connects"), ok(100));
    within(elapsed, 100, 240);
    assert_eq!(attempts.len(), 1, "second attempt must not start before 250 ms");
}

#[test]
fn race_slow_first_loses_to_staggered_second() {
    static LOG: Log = Mutex::new(Vec::new());
    let (result, elapsed, attempts) = simulate(&LOG, &[ok(1000), ok(10)], Some(MS(3000)));
    assert_eq!(result.expect("connects"), ok(10));
    within(elapsed, 255, 450);
    assert_eq!(attempts.len(), 2);
    let gap = attempts[1].at.duration_since(attempts[0].at);
    assert!(gap >= MS(245) && gap <= MS(400), "stagger {gap:?}");
}

#[test]
fn race_first_finishing_wins_even_if_started_first() {
    // A at 0 finishes at 300; B at 250 finishes at 400: A wins.
    static LOG: Log = Mutex::new(Vec::new());
    let (result, elapsed, _) = simulate(&LOG, &[ok(300), ok(150)], Some(MS(3000)));
    assert_eq!(result.expect("connects"), ok(300));
    within(elapsed, 295, 390);
}

#[test]
fn race_hard_failure_starts_the_next_at_once() {
    static LOG: Log = Mutex::new(Vec::new());
    let (result, elapsed, attempts) = simulate(&LOG, &[refused(5), ok(10)], Some(MS(3000)));
    assert_eq!(result.expect("connects"), ok(10));
    within(elapsed, 15, 150);
    assert_eq!(attempts.len(), 2);
}

#[test]
fn race_failure_of_an_older_attempt_starts_the_next_early() {
    // A fails at 400 while B (started 250) hangs: C starts at 400, not 500.
    static LOG: Log = Mutex::new(Vec::new());
    let (result, elapsed, attempts) = simulate(&LOG, &[refused(400), hang(), ok(10)], Some(MS(3000)));
    assert_eq!(result.expect("connects"), ok(10));
    within(elapsed, 405, 490);
    assert_eq!(attempts.len(), 3);
}

#[test]
fn race_two_tarpits_then_good_costs_two_delays() {
    static LOG: Log = Mutex::new(Vec::new());
    let (result, elapsed, attempts) = simulate(&LOG, &[hang(), hang(), ok(10)], Some(MS(3000)));
    assert_eq!(result.expect("connects"), ok(10));
    within(elapsed, 505, 700);
    assert_eq!(attempts.len(), 3);
}

#[test]
fn race_all_refused_reports_the_refusal() {
    static LOG: Log = Mutex::new(Vec::new());
    let (result, elapsed, attempts) = simulate(&LOG, &[refused(5), refused(5), refused(5)], Some(MS(3000)));
    assert_eq!(result.expect_err("fails").kind(), io::ErrorKind::ConnectionRefused);
    within(elapsed, 15, 200);
    assert_eq!(attempts.len(), 3);
}

#[test]
fn race_all_refused_without_deadline_reports_the_refusal() {
    static LOG: Log = Mutex::new(Vec::new());
    let (result, _, _) = simulate(&LOG, &[refused(5), refused(5)], None);
    assert_eq!(result.expect_err("fails").kind(), io::ErrorKind::ConnectionRefused);
}

#[test]
fn race_all_hanging_times_out_at_the_deadline() {
    static LOG: Log = Mutex::new(Vec::new());
    let (result, elapsed, _) = simulate(&LOG, &[hang(), hang()], Some(MS(600)));
    assert_eq!(result.expect_err("times out").kind(), io::ErrorKind::TimedOut);
    within(elapsed, 595, 800);
}

#[test]
fn race_success_after_the_deadline_is_a_timeout() {
    static LOG: Log = Mutex::new(Vec::new());
    let (result, elapsed, _) = simulate(&LOG, &[ok(900)], Some(MS(500)));
    assert_eq!(result.expect_err("times out").kind(), io::ErrorKind::TimedOut);
    within(elapsed, 495, 700);
}

/// Asserts attempts start at least one delay apart, never past `deadline`.
///
/// Bounds, not exact counts: a loaded runner oversleeps each wait.
fn staggered_within(attempts: &[Attempt], deadline: Duration) {
    let first = attempts.first().expect("an attempt started").at;
    for pair in attempts.windows(2) {
        let gap = pair[1].at.duration_since(pair[0].at);
        assert!(gap >= MS(245), "attempts {gap:?} apart");
    }
    for attempt in attempts {
        assert!(attempt.at.duration_since(first) < deadline, "started past the deadline");
    }
}

#[test]
fn race_starts_no_attempt_past_the_deadline() {
    // At most 0, 250, 500 start; 750 is past the 600 ms deadline.
    static LOG: Log = Mutex::new(Vec::new());
    let addrs = [hang(); 10];
    let (result, _, attempts) = simulate(&LOG, &addrs, Some(MS(600)));
    assert_eq!(result.expect_err("times out").kind(), io::ErrorKind::TimedOut);
    assert!((1..=3).contains(&attempts.len()), "{} attempts", attempts.len());
    staggered_within(&attempts, MS(600));
}

#[test]
fn race_sixteen_hanging_addresses_start_about_eight_attempts_in_two_seconds() {
    static LOG: Log = Mutex::new(Vec::new());
    let addrs = [hang(); 16];
    let (result, elapsed, attempts) = simulate(&LOG, &addrs, Some(MS(2000)));
    assert_eq!(result.expect_err("times out").kind(), io::ErrorKind::TimedOut);
    within(elapsed, 1995, 2250);
    assert!((4..=8).contains(&attempts.len()), "{} attempts", attempts.len());
    staggered_within(&attempts, MS(2000));
}

#[test]
fn race_hands_each_attempt_the_remaining_budget() {
    static LOG: Log = Mutex::new(Vec::new());
    let (_, _, attempts) = simulate(&LOG, &[hang(), hang(), ok(10)], Some(MS(2000)));
    assert_eq!(attempts.len(), 3);
    staggered_within(&attempts, MS(2000));
    // Each budget is what was left of the deadline when the attempt started.
    let first = attempts[0].at;
    for attempt in &attempts {
        let budget = attempt.budget.expect("bounded");
        let left = budget + attempt.at.duration_since(first);
        // `at` is taken in the attempt's thread, just after its budget.
        assert!(
            left >= MS(1950) && left <= MS(2050),
            "budget {budget:?} at {:?}",
            attempt.at - first
        );
    }
}

#[test]
fn race_without_deadline_passes_no_budget() {
    static LOG: Log = Mutex::new(Vec::new());
    let (result, _, attempts) = simulate(&LOG, &[ok(10)], None);
    assert!(result.is_ok());
    assert_eq!(attempts[0].budget, None);
}

#[test]
fn race_with_no_address_is_invalid_input() {
    static LOG: Log = Mutex::new(Vec::new());
    let (result, _, attempts) = simulate(&LOG, &[], Some(MS(1000)));
    assert_eq!(result.expect_err("fails").kind(), io::ErrorKind::InvalidInput);
    assert!(attempts.is_empty());
}

#[test]
fn race_past_deadline_starts_nothing() {
    static LOG: Log = Mutex::new(Vec::new());
    let past = Instant::now().checked_sub(MS(10)).expect("monotonic clock past");
    let result = race(&[ok(1)], Some(past), ATTEMPT_DELAY, |a, b| fake(&LOG, a, b));
    assert_eq!(result.expect_err("times out").kind(), io::ErrorKind::TimedOut);
    assert!(LOG.lock().expect("log").is_empty());
}

#[test]
fn race_uses_interleaved_order_through_the_connector_path() {
    // v6 hangs, v4 answers: the issue's case through `interleave` + `race`.
    static LOG: Log = Mutex::new(Vec::new());
    let addrs = interleave(&[v6(3, 0), v6(3, 0), v4(1, 10)]);
    let (result, elapsed, attempts) = simulate(&LOG, &addrs, Some(MS(3000)));
    assert_eq!(result.expect("connects"), v4(1, 10));
    within(elapsed, 255, 450);
    assert_eq!(attempts.len(), 2, "v4 is second after interleaving, not third");
    assert!(attempts[0].addr.is_ipv6() && attempts[1].addr.is_ipv4());
}

// --------------------------------------------------------- real loopback I/O

#[cfg(target_os = "linux")]
/// A listener whose accept queue is full; held clients keep it full.
struct Tarpit {
    addr: SocketAddr,
    listener: TcpListener,
    fillers: Vec<TcpStream>,
}

#[cfg(target_os = "linux")]
impl Tarpit {
    fn on(ip: IpAddr) -> Option<Self> {
        let listener = TcpListener::bind((ip, 0)).ok()?;
        let addr = listener.local_addr().expect("local addr");
        let mut fillers = Vec::new();
        for _ in 0..1024 {
            match TcpStream::connect_timeout(&addr, MS(100)) {
                Ok(stream) => fillers.push(stream),
                Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                    return Some(Self {
                        addr,
                        listener,
                        fillers,
                    });
                }
                Err(error) => panic!("tarpit fill: {error}"),
            }
        }
        panic!("accept queue never filled");
    }

    fn v4() -> Self {
        Self::on(IpAddr::V4(Ipv4Addr::LOCALHOST)).expect("IPv4 loopback")
    }

    /// `None` when the host has no IPv6 loopback (some CI containers).
    fn v6() -> Option<Self> {
        Self::on(IpAddr::V6(Ipv6Addr::LOCALHOST))
    }
}

#[cfg(unix)]
/// A port with nothing listening: connects are refused at once.
fn closed(ip: IpAddr) -> SocketAddr {
    let listener = TcpListener::bind((ip, 0)).expect("bind");
    listener.local_addr().expect("local addr")
}

/// Request line and body as a server saw them.
type Request = (String, Vec<u8>);

/// A keep-alive HTTP/1.1 server answering `200 ok`.
#[derive(Clone)]
struct Server {
    addr: SocketAddr,
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Request>>>,
}

#[derive(Clone, Copy)]
enum Mode {
    KeepAlive,
    /// Closes the socket after each response without saying so.
    SilentClose,
    /// Reads the request, never answers.
    Hang,
    /// Answers with a body of this many bytes.
    Big(usize),
}

impl Server {
    fn start(mode: Mode) -> Self {
        Self::start_on(IpAddr::V4(Ipv4Addr::LOCALHOST), mode)
    }

    fn start_on(ip: IpAddr, mode: Mode) -> Self {
        let listener = TcpListener::bind((ip, 0)).expect("bind");
        let server = Self {
            addr: listener.local_addr().expect("local addr"),
            connections: Arc::new(AtomicUsize::new(0)),
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let shared = server.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                shared.connections.fetch_add(1, Ordering::SeqCst);
                let shared = shared.clone();
                std::thread::spawn(move || shared.serve(stream, mode));
            }
        });
        server
    }

    fn serve(&self, stream: TcpStream, mode: Mode) {
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut writer = stream;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 {
                    return;
                }
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().expect("length");
                }
            }
            let mut body = vec![0; length];
            if reader.read_exact(&mut body).is_err() {
                return;
            }
            self.requests
                .lock()
                .expect("requests")
                .push((line.trim_end().to_owned(), body));
            let size = match mode {
                Mode::Hang => {
                    std::thread::sleep(Duration::from_mins(1));
                    return;
                }
                Mode::Big(size) => size,
                Mode::KeepAlive | Mode::SilentClose => 2,
            };
            let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {size}\r\n\r\n");
            if writer.write_all(head.as_bytes()).is_err() || writer.write_all(&vec![b'k'; size]).is_err() {
                return;
            }
            if matches!(mode, Mode::SilentClose) {
                let _ = writer.shutdown(Shutdown::Both);
                return;
            }
        }
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().expect("requests").clone()
    }
}

fn connect_real(addrs: &[SocketAddr], deadline: Duration) -> (io::Result<TcpStream>, Duration) {
    let start = Instant::now();
    let result = race(&interleave(addrs), Some(start + deadline), ATTEMPT_DELAY, connect_tcp);
    (result, start.elapsed())
}

#[cfg(target_os = "linux")]
#[test]
fn tarpit_really_hangs_a_plain_connect() {
    let tarpit = Tarpit::v4();
    let start = Instant::now();
    let result = TcpStream::connect_timeout(&tarpit.addr, MS(700));
    assert_eq!(result.expect_err("hangs").kind(), io::ErrorKind::TimedOut);
    within(start.elapsed(), 695, 900);
}

#[cfg(target_os = "linux")]
#[test]
fn real_v4_tarpit_then_good_connects_after_one_delay() {
    let tarpit = Tarpit::v4();
    let server = Server::start(Mode::KeepAlive);
    let (result, elapsed) = connect_real(&[tarpit.addr, server.addr], MS(3000));
    assert_eq!(result.expect("connects").peer_addr().expect("peer"), server.addr);
    within(elapsed, 245, 600);
}

#[cfg(target_os = "linux")]
#[test]
fn real_issue_case_broken_v6_then_good_v4() {
    let Some(tarpit) = Tarpit::v6() else {
        eprintln!("skipped: no IPv6 loopback");
        return;
    };
    let server = Server::start(Mode::KeepAlive);
    let (result, elapsed) = connect_real(&[tarpit.addr, server.addr], MS(3000));
    assert_eq!(result.expect("connects").peer_addr().expect("peer"), server.addr);
    within(elapsed, 245, 600);
}

#[cfg(unix)]
#[test]
fn real_unreachable_v6_falls_through_at_once() {
    let server = Server::start(Mode::KeepAlive);
    let (result, elapsed) = connect_real(&[closed(IpAddr::V6(Ipv6Addr::LOCALHOST)), server.addr], MS(3000));
    assert!(result.is_ok());
    within(elapsed, 0, 150);
}

#[test]
fn real_healthy_v6_wins_without_waiting() {
    if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
        eprintln!("skipped: no IPv6 loopback");
        return;
    }
    let six = Server::start_on(IpAddr::V6(Ipv6Addr::LOCALHOST), Mode::KeepAlive);
    let four = Server::start(Mode::KeepAlive);
    let (result, elapsed) = connect_real(&[six.addr, four.addr], MS(3000));
    assert_eq!(result.expect("connects").peer_addr().expect("peer"), six.addr);
    within(elapsed, 0, 150);
}

#[cfg(target_os = "linux")]
#[test]
fn real_all_tarpits_time_out_at_the_deadline() {
    let one = Tarpit::v4();
    let two = Tarpit::v4();
    let (result, elapsed) = connect_real(&[one.addr, two.addr], MS(700));
    assert_eq!(result.expect_err("times out").kind(), io::ErrorKind::TimedOut);
    within(elapsed, 695, 950);
}

#[cfg(target_os = "linux")]
#[test]
fn real_loser_socket_is_closed_once_it_connects_late() {
    let Tarpit {
        addr,
        listener,
        fillers,
    } = Tarpit::v4();
    let server = Server::start(Mode::KeepAlive);
    let (result, _) = connect_real(&[addr, server.addr], MS(10_000));
    let winner = result.expect("connects");
    assert_eq!(winner.peer_addr().expect("peer"), server.addr);

    // Free the queue: the loser's retransmitted SYN (after ~1 s) now lands.
    let filler_ports: HashSet<SocketAddr> = fillers.iter().map(|s| s.local_addr().expect("local")).collect();
    drop(fillers);
    listener.set_nonblocking(false).expect("blocking");
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(Instant::now() < deadline, "loser never connected");
        let (mut stream, peer) = listener.accept().expect("accept");
        if filler_ports.contains(&peer) {
            continue;
        }
        stream.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
        let mut byte = [0_u8];
        assert_eq!(stream.read(&mut byte).expect("EOF, not a hang"), 0, "loser closed");
        return;
    }
}

// ------------------------------------------------------------- whole agents

/// Resolves each host to fixed addresses, ignoring DNS.
#[derive(Debug)]
struct Fixed(BTreeMap<String, Vec<SocketAddr>>);

impl Fixed {
    fn one(host: &str, addrs: &[SocketAddr]) -> Self {
        Self(BTreeMap::from([(host.to_owned(), addrs.to_vec())]))
    }
}

impl Resolver for Fixed {
    fn resolve(&self, uri: &Uri, _: &Config, _: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().unwrap_or_default();
        let list = self.0.get(host).ok_or(ureq::Error::HostNotFound)?;
        let mut addrs = self.empty();
        for addr in list {
            let mut addr = *addr;
            if addr.port() == 0 {
                addr.set_port(uri.port_u16().unwrap_or(80));
            }
            addrs.push(addr);
        }
        Ok(addrs)
    }
}

fn config(global: Duration, proxy: Option<Proxy>) -> Config {
    ureq::Agent::config_builder()
        .timeout_global(Some(global))
        .http_status_as_error(false)
        .proxy(proxy)
        .build()
}

fn eyeballs_agent(resolver: Fixed, global: Duration, proxy: Option<Proxy>) -> ureq::Agent {
    ureq::Agent::with_parts(config(global, proxy), chain(), resolver)
}

fn default_agent(resolver: Fixed, global: Duration) -> ureq::Agent {
    ureq::Agent::with_parts(config(global, None), DefaultConnector::default(), resolver)
}

fn post(agent: &ureq::Agent, url: &str, body: &[u8]) -> (Result<(u16, Vec<u8>), ureq::Error>, Duration) {
    let start = Instant::now();
    let result = agent.post(url).send(body).and_then(|mut response| {
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_vec()?;
        Ok((status, body))
    });
    (result, start.elapsed())
}

fn url(server: &Server) -> String {
    format!("http://svc.test:{}/v1/metrics", server.addr.port())
}

#[cfg(target_os = "linux")]
#[test]
fn agent_broken_first_address_exports_well_inside_the_budget() {
    let tarpit = Tarpit::v6().unwrap_or_else(Tarpit::v4);
    let server = Server::start(Mode::KeepAlive);
    let agent = eyeballs_agent(Fixed::one("svc.test", &[tarpit.addr, server.addr]), MS(3000), None);
    let (result, elapsed) = post(&agent, &url(&server), b"metrics");
    assert_eq!(result.expect("exported"), (200, b"kk".to_vec()));
    within(elapsed, 245, 700);
    assert_eq!(server.requests()[0].1, b"metrics");
}

/// The bug: ureq's own connector gives the dead first address 2 of the 3 s.
#[cfg(target_os = "linux")]
#[test]
fn baseline_default_connector_spends_two_seconds_on_the_dead_address() {
    let tarpit = Tarpit::v6().unwrap_or_else(Tarpit::v4);
    let server = Server::start(Mode::KeepAlive);
    let agent = default_agent(Fixed::one("svc.test", &[tarpit.addr, server.addr]), MS(3000));
    let (result, elapsed) = post(&agent, &url(&server), b"metrics");
    assert!(result.is_ok(), "slow but succeeds");
    within(elapsed, 1950, 2600);
}

/// With the 2 s shutdown cap, the default connector never gets to IPv4.
#[cfg(target_os = "linux")]
#[test]
fn baseline_default_connector_misses_a_two_second_cap() {
    let tarpit = Tarpit::v6().unwrap_or_else(Tarpit::v4);
    let server = Server::start(Mode::KeepAlive);
    let agent = default_agent(Fixed::one("svc.test", &[tarpit.addr, server.addr]), MS(3000));
    let handle = std::thread::spawn(move || post(&agent, &url(&server), b"x").0.is_ok());
    std::thread::sleep(MS(2000));
    assert!(!handle.is_finished(), "default connector still connecting at the cap");
}

#[cfg(target_os = "linux")]
#[test]
fn agent_all_dead_addresses_report_a_timeout() {
    let one = Tarpit::v4();
    let two = Tarpit::v4();
    let agent = eyeballs_agent(Fixed::one("svc.test", &[one.addr, two.addr]), MS(1000), None);
    let (result, elapsed) = post(&agent, "http://svc.test:0/v1/metrics", b"x");
    assert!(matches!(result, Err(ureq::Error::Timeout(_))), "{result:?}");
    within(elapsed, 950, 1300);
}

#[cfg(unix)]
#[test]
fn agent_all_refused_reports_io_refused() {
    let agent = eyeballs_agent(
        Fixed::one("svc.test", &[closed(IpAddr::V4(Ipv4Addr::LOCALHOST))]),
        MS(1000),
        None,
    );
    let (result, _) = post(&agent, "http://svc.test:0/v1/metrics", b"x");
    match result {
        Err(ureq::Error::Io(error)) => assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused),
        other => panic!("expected refused, got {other:?}"),
    }
}

#[test]
fn agent_reuses_a_pooled_connection() {
    let server = Server::start(Mode::KeepAlive);
    let agent = eyeballs_agent(Fixed::one("svc.test", &[server.addr]), MS(3000), None);
    for round in 0..5 {
        let (result, _) = post(&agent, &url(&server), &[round]);
        assert_eq!(result.expect("sent").0, 200);
    }
    assert_eq!(server.connections(), 1, "is_open keeps the socket in the pool");
    assert_eq!(server.requests().len(), 5);
}

#[test]
fn agent_replaces_a_pooled_connection_the_server_closed() {
    let server = Server::start(Mode::SilentClose);
    let agent = eyeballs_agent(Fixed::one("svc.test", &[server.addr]), MS(3000), None);
    for _ in 0..3 {
        let (result, _) = post(&agent, &url(&server), b"x");
        assert_eq!(result.expect("sent").0, 200);
        std::thread::sleep(MS(50));
    }
    assert_eq!(server.connections(), 3);
}

#[test]
fn agent_read_timeout_is_a_ureq_timeout() {
    let server = Server::start(Mode::Hang);
    let agent = eyeballs_agent(Fixed::one("svc.test", &[server.addr]), MS(800), None);
    let (result, elapsed) = post(&agent, &url(&server), b"x");
    assert!(matches!(result, Err(ureq::Error::Timeout(_))), "{result:?}");
    within(elapsed, 750, 1200);
}

/// Shuts `agent` down while a request blocks reading; returns how long the
/// request took and whether it failed.
fn shut_while_reading(agent: &ureq::Agent, server: &Server) -> (bool, Duration) {
    let worker = {
        let agent = agent.clone();
        let url = url(server);
        std::thread::spawn(move || post(&agent, &url, b"x"))
    };
    std::thread::sleep(MS(300));
    agent.clone().shutdown();
    let (result, elapsed) = worker.join().expect("worker");
    (result.is_err(), elapsed)
}

/// `Agent::shutdown` interrupts a blocked read exactly as with ureq's own
/// connector: at once on unix. Windows may not wake a blocked `recv` on a
/// socket shutdown, so there only the parity is checked.
#[test]
fn agent_shutdown_interrupts_a_blocked_read_like_ureq() {
    let server = Server::start(Mode::Hang);
    let resolver = || Fixed::one("svc.test", &[server.addr]);
    let global = Duration::from_secs(5);
    let (ours_failed, ours) = shut_while_reading(&eyeballs_agent(resolver(), global, None), &server);
    let (theirs_failed, theirs) = shut_while_reading(&default_agent(resolver(), global), &server);
    assert!(ours_failed && theirs_failed);
    let quick = Duration::from_secs(2);
    assert_eq!(ours < quick, theirs < quick, "Eyeballs {ours:?}, ureq {theirs:?}");
    if cfg!(unix) {
        assert!(ours < quick, "shutdown took {ours:?}");
    }
}

#[test]
fn agent_large_request_and_response_bodies_cross_intact() {
    let server = Server::start(Mode::Big(3 * 1024 * 1024));
    let agent = eyeballs_agent(Fixed::one("svc.test", &[server.addr]), Duration::from_secs(10), None);
    let body: Vec<u8> = (0..4 * 1024 * 1024).map(|i: u32| (i % 251) as u8).collect();
    let (result, _) = post(&agent, &url(&server), &body);
    let (status, answer) = result.expect("sent");
    assert_eq!(status, 200);
    assert_eq!(answer.len(), 3 * 1024 * 1024);
    assert_eq!(server.requests()[0].1, body);
}

/// A CONNECT proxy that maps `svc.test` to `target` and records each line.
fn connect_proxy(target: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let lines = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&lines);
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let kept = Arc::clone(&kept);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(client.try_clone().expect("clone"));
                let mut line = String::new();
                reader.read_line(&mut line).expect("line");
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).expect("header");
                    if header.trim_end().is_empty() {
                        break;
                    }
                }
                kept.lock().expect("lines").push(line.trim_end().to_owned());
                let upstream = TcpStream::connect(target).expect("upstream");
                let mut answer = client.try_clone().expect("clone");
                answer
                    .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .expect("answer");
                pipe(reader.into_inner(), upstream);
            });
        }
    });
    (addr, lines)
}

fn pipe(client: TcpStream, upstream: TcpStream) {
    let (mut c_read, mut u_write) = (client.try_clone().expect("clone"), upstream.try_clone().expect("clone"));
    let (mut u_read, mut c_write) = (upstream, client);
    std::thread::spawn(move || {
        let _ = io::copy(&mut c_read, &mut u_write);
        let _ = u_write.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut u_read, &mut c_write);
    let _ = c_write.shutdown(Shutdown::Write);
}

#[cfg(target_os = "linux")]
#[test]
fn agent_connect_proxy_is_reached_through_eyeballs() {
    let tarpit = Tarpit::v4();
    let server = Server::start(Mode::KeepAlive);
    let (proxy, lines) = connect_proxy(server.addr);
    let resolver = Fixed(BTreeMap::from([
        ("proxy.test".to_owned(), vec![tarpit.addr, proxy]),
        ("svc.test".to_owned(), vec![server.addr]),
    ]));
    let proxy = Proxy::new(&format!("http://proxy.test:{}", proxy.port())).expect("proxy");
    let agent = eyeballs_agent(resolver, MS(3000), Some(proxy));
    let (result, elapsed) = post(&agent, &url(&server), b"via-proxy");
    assert_eq!(result.expect("sent").0, 200);
    within(elapsed, 245, 800);
    assert_eq!(
        lines.lock().expect("lines")[0],
        format!("CONNECT svc.test:{} HTTP/1.1", server.addr.port())
    );
    assert_eq!(server.requests()[0].1, b"via-proxy");
}

/// A minimal SOCKS5 server (no auth, CONNECT); maps any target to `target`.
fn socks5(target: SocketAddr) -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let served = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&served);
    std::thread::spawn(move || {
        for mut client in listener.incoming().flatten() {
            let count = Arc::clone(&count);
            std::thread::spawn(move || {
                let mut head = [0_u8; 2];
                client.read_exact(&mut head).expect("greeting");
                let mut methods = vec![0; usize::from(head[1])];
                client.read_exact(&mut methods).expect("methods");
                client.write_all(&[5, 0]).expect("choose no auth");
                let mut request = [0_u8; 4];
                client.read_exact(&mut request).expect("request");
                let skip = match request[3] {
                    1 => 4,
                    4 => 16,
                    _ => {
                        let mut len = [0_u8];
                        client.read_exact(&mut len).expect("name length");
                        usize::from(len[0])
                    }
                };
                let mut rest = vec![0; skip + 2];
                client.read_exact(&mut rest).expect("address");
                let upstream = TcpStream::connect(target).expect("upstream");
                client.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).expect("reply");
                count.fetch_add(1, Ordering::SeqCst);
                pipe(client, upstream);
            });
        }
    });
    (addr, served)
}

#[test]
fn agent_socks_proxy_bypasses_eyeballs_and_still_works() {
    let server = Server::start(Mode::KeepAlive);
    let (socks, socks_hits) = socks5(server.addr);
    let resolver = Fixed(BTreeMap::from([
        ("socks.test".to_owned(), vec![socks]),
        ("svc.test".to_owned(), vec![server.addr]),
    ]));
    let proxy = Proxy::new(&format!("socks5://socks.test:{}", socks.port())).expect("proxy");
    let agent = eyeballs_agent(resolver, MS(3000), Some(proxy));
    let (result, _) = post(&agent, &url(&server), b"via-socks");
    assert_eq!(result.expect("sent").0, 200);
    assert_eq!(socks_hits.load(Ordering::SeqCst), 1);
    assert_eq!(server.requests()[0].1, b"via-socks");
}

#[cfg(target_os = "linux")]
#[test]
fn agent_concurrent_requests_each_survive_a_dead_first_address() {
    let tarpit = Arc::new(Tarpit::v4());
    let server = Server::start(Mode::KeepAlive);
    let agent = eyeballs_agent(Fixed::one("svc.test", &[tarpit.addr, server.addr]), MS(3000), None);
    let workers: Vec<_> = (0..8_u8)
        .map(|n| {
            let agent = agent.clone();
            let url = url(&server);
            std::thread::spawn(move || post(&agent, &url, &[n]))
        })
        .collect();
    for worker in workers {
        let (result, elapsed) = worker.join().expect("worker");
        assert_eq!(result.expect("sent").0, 200);
        assert!(elapsed < MS(1200), "{elapsed:?}");
    }
    assert_eq!(server.requests().len(), 8);
}
