//! Tests for ureq-eyeballs.
//!
//! A "tarpit" is a loopback listener whose accept queue is full: the kernel
//! drops further SYNs, so a connect hangs exactly as on broken IPv6. Linux
//! only: Windows refuses instead. Tests with a closed port are unix only:
//! Windows retries a refused connect for about two seconds. The timing
//! bounds are generous for loaded machines.

use std::assert_matches;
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

use crate::Eyeballs;
use crate::connector::connect_tcp;
use crate::race::{interleave, race};
use crate::transport::update;

/// ureq's default chain over plain HTTP, with [`Eyeballs`] as its TCP step.
fn chain() -> impl Connector {
    ().chain(SocksConnector::default())
        .chain(ConnectProxyConnector::default())
        .chain(Eyeballs)
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn v4(last: u8, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, last)), port)
}

fn v6(last: u16, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, last)), port)
}

// ---------------------------------------------------------------- interleave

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

#[test]
fn timeout_update_sets_only_changes_and_tolerates_the_macos_refusal() {
    let mut current = None;
    let mut calls = 0;
    update(&mut current, Some(ms(5)), |_| {
        calls += 1;
        Ok(())
    })
    .expect("set");
    update(&mut current, Some(ms(5)), |_| {
        calls += 1;
        Ok(())
    })
    .expect("unchanged");
    assert_eq!((calls, current), (1, Some(ms(5))));

    let refused = update(&mut current, Some(ms(7)), |_| Err(io::ErrorKind::InvalidInput.into()));
    assert_eq!(refused.is_ok(), cfg!(target_os = "macos"));
    assert_eq!(current, Some(ms(5)), "a refused change is not cached");
}

// ------------------------------------------------------------ simulated race
//
// The fake connect reads its script from the address: port = latency in ms;
// last segment 1 = connects, 2 = refused, 3 = hangs for 30 s.

#[derive(Debug, Clone, Copy)]
struct Attempt {
    budget: Option<Duration>,
    at: Instant,
}

type Log = Mutex<Vec<Attempt>>;

fn fake(log: &'static Log, addr: SocketAddr, budget: Option<Duration>) -> io::Result<SocketAddr> {
    log.lock().expect("log").push(Attempt {
        budget,
        at: Instant::now(),
    });
    let last = match addr.ip() {
        IpAddr::V4(ip) => u16::from(ip.octets()[3]),
        IpAddr::V6(ip) => ip.segments()[7],
    };
    match last {
        1 => {
            std::thread::sleep(ms(u64::from(addr.port())));
            Ok(addr)
        }
        2 => {
            std::thread::sleep(ms(u64::from(addr.port())));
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
fn simulate(addrs: &[SocketAddr], deadline: Option<Duration>) -> (io::Result<SocketAddr>, Duration, Vec<Attempt>) {
    // `'static` for the attempt threads; one small leak per race.
    let log: &'static Log = Box::leak(Box::default());
    let start = Instant::now();
    let result = race(addrs, deadline.map(|d| start + d), move |a, b| fake(log, a, b));
    let elapsed = start.elapsed();
    let attempts = log.lock().expect("log").clone();
    (result, elapsed, attempts)
}

fn within(elapsed: Duration, low: u64, high: u64) {
    assert!(
        elapsed >= ms(low) && elapsed <= ms(high),
        "elapsed {elapsed:?} not in {low}..={high} ms"
    );
}

const SLACK_MS: u64 = 2000;

/// Races `addrs` and checks the outcome, the least elapsed ms, and the attempt count.
///
/// The ceiling is the floor plus [`SLACK_MS`], since a loaded runner
/// oversleeps; fixtures make a regressed race overshoot the slack.
fn race_outcome(
    addrs: &[SocketAddr],
    deadline: Option<u64>,
    expected: Result<SocketAddr, io::ErrorKind>,
    low: u64,
    count: usize,
) {
    let (result, elapsed, attempts) = simulate(addrs, deadline.map(ms));
    match (result, expected) {
        (Ok(won), Ok(want)) => assert_eq!(won, want),
        (Err(error), Err(want)) => assert_eq!(error.kind(), want),
        (result, _) => panic!("{result:?}"),
    }
    assert!(
        elapsed >= ms(low) && elapsed <= ms(low + SLACK_MS),
        "elapsed {elapsed:?}"
    );
    assert_eq!(attempts.len(), count);
}

#[test]
fn race_outcome_single_fast_address() {
    race_outcome(&[ok(10)], Some(3000), Ok(ok(10)), 10, 1);
}

#[test]
fn race_outcome_answer_before_the_delay() {
    race_outcome(&[ok(100), ok(10)], Some(3000), Ok(ok(100)), 100, 1);
}

#[test]
fn race_outcome_slow_first_staggered_second() {
    race_outcome(&[ok(9000), ok(10)], Some(3000), Ok(ok(10)), 255, 2);
}

#[test]
fn race_outcome_first_to_finish_wins() {
    race_outcome(&[ok(700), ok(600)], Some(3000), Ok(ok(700)), 695, 2);
}

#[test]
fn race_outcome_failure_starts_the_next() {
    let addrs: Vec<_> = [refused(5); 11].into_iter().chain([ok(10)]).collect();
    race_outcome(&addrs, Some(3000), Ok(ok(10)), 65, 12);
}

#[test]
fn race_outcome_older_failure_starts_the_next() {
    race_outcome(&[refused(400), hang(), ok(10)], Some(3000), Ok(ok(10)), 405, 3);
}

#[test]
fn race_outcome_two_dead_then_good() {
    race_outcome(&[hang(), hang(), ok(10)], Some(3000), Ok(ok(10)), 505, 3);
}

#[test]
fn race_outcome_dead_v6_interleaved_before_v4() {
    let addrs = interleave(&[v6(3, 0), v6(3, 0), v4(1, 10)]);
    race_outcome(&addrs, Some(3000), Ok(v4(1, 10)), 255, 2);
}

#[test]
fn race_outcome_all_refused() {
    race_outcome(
        &[refused(5); 12],
        Some(3000),
        Err(io::ErrorKind::ConnectionRefused),
        60,
        12,
    );
}

#[test]
fn race_outcome_all_refused_no_deadline() {
    race_outcome(
        &[refused(5), refused(5)],
        None,
        Err(io::ErrorKind::ConnectionRefused),
        10,
        2,
    );
}

#[test]
fn race_outcome_all_dead() {
    race_outcome(&[hang(), hang()], Some(600), Err(io::ErrorKind::TimedOut), 595, 2);
}

#[test]
fn race_outcome_success_after_the_deadline() {
    race_outcome(&[ok(9000)], Some(500), Err(io::ErrorKind::TimedOut), 495, 1);
}

#[test]
fn race_outcome_no_address() {
    race_outcome(&[], Some(1000), Err(io::ErrorKind::ConnectionRefused), 0, 0);
}

/// Asserts attempts start at least one delay apart, never past `deadline`.
fn staggered_within(attempts: &[Attempt], deadline: Duration) {
    let first = attempts.first().expect("an attempt started").at;
    for pair in attempts.windows(2) {
        let gap = pair[1].at.duration_since(pair[0].at);
        assert!(gap >= ms(245), "attempts {gap:?} apart");
    }
    for attempt in attempts {
        assert!(attempt.at.duration_since(first) < deadline, "started past the deadline");
    }
}

#[test]
fn race_starts_no_attempt_past_the_deadline() {
    // At most 0, 250, 500 start; a loaded runner may wake late and start fewer.
    let (result, _, attempts) = simulate(&[hang(); 10], Some(ms(600)));
    assert_eq!(result.expect_err("times out").kind(), io::ErrorKind::TimedOut);
    assert!((1..=3).contains(&attempts.len()), "{} attempts", attempts.len());
    staggered_within(&attempts, ms(600));
}

#[test]
fn race_hands_each_attempt_the_remaining_budget() {
    let (_, _, attempts) = simulate(&[hang(), hang(), ok(10)], Some(ms(2000)));
    assert_eq!(attempts.len(), 3);
    staggered_within(&attempts, ms(2000));
    let first = attempts[0].at;
    for attempt in &attempts {
        let budget = attempt.budget.expect("bounded");
        // `at` is taken in the attempt's thread, just after its budget.
        let left = budget + attempt.at.duration_since(first);
        assert!(left >= ms(1950) && left <= ms(2050), "budget {budget:?}");
    }
}

#[test]
fn race_without_deadline_passes_no_budget() {
    let (result, _, attempts) = simulate(&[ok(10)], None);
    assert!(result.is_ok());
    assert_eq!(attempts[0].budget, None);
}

#[test]
fn race_past_deadline_starts_nothing() {
    static LOG: Log = Mutex::new(Vec::new());
    let past = Instant::now().checked_sub(ms(10)).expect("monotonic clock past");
    let result = race(&[ok(1)], Some(past), |a, b| fake(&LOG, a, b));
    assert_eq!(result.expect_err("times out").kind(), io::ErrorKind::TimedOut);
    assert!(LOG.lock().expect("log").is_empty());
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
            match TcpStream::connect_timeout(&addr, ms(100)) {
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
///
/// Port 9 (discard): a freed ephemeral port could be taken by another test.
fn closed(ip: IpAddr) -> SocketAddr {
    SocketAddr::new(ip, 9)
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
    let result = race(&interleave(addrs), Some(start + deadline), connect_tcp);
    (result, start.elapsed())
}

#[cfg(target_os = "linux")]
#[test]
fn real_dead_first_address_then_good_connects_after_one_delay() {
    let tarpit = Tarpit::v6().unwrap_or_else(Tarpit::v4);
    let server = Server::start(Mode::KeepAlive);
    let (result, elapsed) = connect_real(&[tarpit.addr, server.addr], ms(3000));
    assert_eq!(result.expect("connects").peer_addr().expect("peer"), server.addr);
    within(elapsed, 245, 600);
}

#[cfg(unix)]
#[test]
fn real_unreachable_v6_falls_through_at_once() {
    let server = Server::start(Mode::KeepAlive);
    let (result, elapsed) = connect_real(&[closed(IpAddr::V6(Ipv6Addr::LOCALHOST)), server.addr], ms(3000));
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
    let (result, elapsed) = connect_real(&[six.addr, four.addr], ms(3000));
    assert_eq!(result.expect("connects").peer_addr().expect("peer"), six.addr);
    within(elapsed, 0, 150);
}

#[cfg(target_os = "linux")]
#[test]
fn real_all_tarpits_time_out_at_the_deadline() {
    let one = Tarpit::v4();
    let two = Tarpit::v4();
    let (result, elapsed) = connect_real(&[one.addr, two.addr], ms(700));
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
    let (result, _) = connect_real(&[addr, server.addr], ms(10_000));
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
    let agent = eyeballs_agent(Fixed::one("svc.test", &[tarpit.addr, server.addr]), ms(3000), None);
    let (result, elapsed) = post(&agent, &url(&server), b"metrics");
    assert_eq!(result.expect("exported"), (200, b"kk".to_vec()));
    within(elapsed, 245, 700);
    assert_eq!(server.requests()[0].1, b"metrics");
}

#[cfg(target_os = "linux")]
#[test]
fn agent_all_dead_addresses_report_a_timeout() {
    let one = Tarpit::v4();
    let two = Tarpit::v4();
    let agent = eyeballs_agent(Fixed::one("svc.test", &[one.addr, two.addr]), ms(1000), None);
    let (result, elapsed) = post(&agent, "http://svc.test:0/v1/metrics", b"x");
    assert_matches!(result, Err(ureq::Error::Timeout(_)));
    within(elapsed, 950, 1300);
}

#[cfg(unix)]
#[test]
fn agent_all_refused_reports_io_refused() {
    let agent = eyeballs_agent(
        Fixed::one("svc.test", &[closed(IpAddr::V4(Ipv4Addr::LOCALHOST))]),
        ms(1000),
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
    let agent = eyeballs_agent(Fixed::one("svc.test", &[server.addr]), ms(3000), None);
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
    let agent = eyeballs_agent(Fixed::one("svc.test", &[server.addr]), ms(3000), None);
    for _ in 0..3 {
        let (result, _) = post(&agent, &url(&server), b"x");
        assert_eq!(result.expect("sent").0, 200);
        std::thread::sleep(ms(50));
    }
    assert_eq!(server.connections(), 3);
}

#[test]
fn agent_read_timeout_is_a_ureq_timeout() {
    let server = Server::start(Mode::Hang);
    let agent = eyeballs_agent(Fixed::one("svc.test", &[server.addr]), ms(800), None);
    let (result, elapsed) = post(&agent, &url(&server), b"x");
    assert_matches!(result, Err(ureq::Error::Timeout(_)));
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
    std::thread::sleep(ms(300));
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

/// The proxy's own connection goes through `Eyeballs`; on Linux its first
/// address is dead.
#[test]
fn agent_connect_proxy_is_reached_through_eyeballs() {
    let server = Server::start(Mode::KeepAlive);
    let (proxy, lines) = connect_proxy(server.addr);
    #[cfg(target_os = "linux")]
    let tarpit = Tarpit::v4();
    #[cfg(target_os = "linux")]
    let proxy_addrs = vec![tarpit.addr, proxy];
    #[cfg(not(target_os = "linux"))]
    let proxy_addrs = vec![proxy];
    let resolver = Fixed(BTreeMap::from([
        ("proxy.test".to_owned(), proxy_addrs),
        ("svc.test".to_owned(), vec![server.addr]),
    ]));
    let proxy = Proxy::new(&format!("http://proxy.test:{}", proxy.port())).expect("proxy");
    let agent = eyeballs_agent(resolver, ms(3000), Some(proxy));
    let (result, elapsed) = post(&agent, &url(&server), b"via-proxy");
    assert_eq!(result.expect("sent").0, 200);
    assert!(elapsed < ms(1500), "{elapsed:?}");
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
    let agent = eyeballs_agent(resolver, ms(3000), Some(proxy));
    let (result, _) = post(&agent, &url(&server), b"via-socks");
    assert_eq!(result.expect("sent").0, 200);
    assert_eq!(socks_hits.load(Ordering::SeqCst), 1);
    assert_eq!(server.requests()[0].1, b"via-socks");
}
