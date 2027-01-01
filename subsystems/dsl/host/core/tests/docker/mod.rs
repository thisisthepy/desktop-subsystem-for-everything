//! Docker, installed from the distribution's own packages, as a user of WSL has it there.
//!
//! Everything a user does with it is a check by itself, and one that fails keeps no other from
//! running: installing it takes minutes, so one run tells of all of them. Docker's images are few
//! and small, and come through a mirror of Docker's registry, which lets nobody without an account
//! fetch many.

use std::io::{Read as _, Write as _};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs as _, UdpSocket,
};
use std::time::{Duration, Instant};

use super::{shell, tarballs, Shell};

/// How long a program of the host waits for an answer.
const LIMIT: Duration = Duration::from_secs(60);

/// `says`: a web server that says `$1` at port `$2` or 80, in place of a container's command. A
/// container that starts again has the files it had.
const SAYS: &str = r#"
says() { echo "mkdir -p /www && echo $1 > /www/index.html && exec httpd -f -p ${2:-80} -h /www"; }
# Asks a server that may not listen yet.
asks() { echo "for i in 1 2 3 4 5 6 7 8 9 10; do wget -q -T 5 -O - $1 && exit; sleep 1; done; exit 1"; }
"#;

/// The checks that were made, and those that failed.
#[derive(Default)]
struct Checks {
    failed: Vec<String>,
}

impl Checks {
    fn check(&mut self, name: &str, does: impl FnOnce() -> Result<(), String>) {
        println!("== l_fr21: {name}");
        let begin = Instant::now();
        let done = does();
        let took = begin.elapsed().as_secs_f32();
        match done {
            Ok(()) => println!("== l_fr21 ok: {name} ({took:.1} s)"),
            Err(why) => {
                println!("== l_fr21 FAILED: {name} ({took:.1} s): {why}");
                self.failed.push(format!("{name}: {why}"));
            }
        }
    }

    /// One of the internet. When it fails, it is said who else reaches that.
    fn internet(&mut self, shell: &Shell, name: &str, does: impl FnOnce() -> Result<(), String>) {
        let failed = self.failed.len();
        self.check(name, does);
        if self.failed.len() > failed {
            say_what_is_reached(shell);
        }
    }
}

/// Says which servers a program of the host reaches, and which one of the distribution's that is in
/// no container: whether it is the host's network that does not answer, or the way out of the guest.
fn say_what_is_reached(shell: &Shell) {
    let named = ("archive.ubuntu.com", 80).to_socket_addrs();
    let named = named.into_iter().flatten().filter(SocketAddr::is_ipv4);
    let mut servers = vec![SocketAddr::from(([1, 1, 1, 1], 80))];
    servers.extend(named);
    std::thread::scope(|threads| {
        for to in servers {
            threads.spawn(move || {
                let begin = Instant::now();
                let made = TcpStream::connect_timeout(&to, Duration::from_secs(10));
                let took = begin.elapsed().as_millis();
                let from = made.and_then(|link| link.local_addr());
                println!("== the host to {to}: {from:?} after {took} ms");
                let ask = format!(
                    "exec 3<> /dev/tcp/{}/{} && echo reached",
                    to.ip(),
                    to.port()
                );
                let begin = Instant::now();
                let said = shell.run(&["timeout", "30", "bash", "-c", &ask]);
                let took = begin.elapsed().as_millis();
                println!(
                    "== the distribution to {to}: {} after {took} ms",
                    said.status
                );
            });
        }
    });
    say_what_was_lost(shell);
}

/// Says how far each connection of a container's came that the guest forwards and nothing came of. One
/// that its container left without a word is known for that after a minute.
fn say_what_was_lost(shell: &Shell) {
    shell.run(&["sh", "-c", "date; dmesg --time-format iso | grep forward:"]);
    // Which program ended by a fault, and where.
    let faults = "dmesg --time-format iso | grep -A 30 'fatal signal'";
    shell.run(&["sh", "-c", faults]);
}

/// Fails with what was said when it is not as it should be.
fn expect(is: bool, said: &str) -> Result<(), String> {
    is.then_some(()).ok_or_else(|| format!("it said {said:?}"))
}

impl Shell {
    /// Runs `script` in a shell of the distribution for at most `seconds`, and gives what it wrote.
    /// The script ends at the first command that fails.
    fn tries(&self, seconds: u32, script: &str) -> Result<String, String> {
        let limit = seconds.to_string();
        let script = format!("set -e\n{SAYS}\n{script}");
        let done = self.feed(&["timeout", &limit, "sh"], &script);
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
        match done.status.code() {
            Some(0) => {
                self.opens_beside();
                Ok(text(&done.stdout))
            }
            Some(124) => {
                self.say_where_processors_are();
                Err(format!("it did not end in {seconds} s"))
            }
            _ => {
                let said = text(&done.stderr);
                let last: Vec<&str> = said.lines().rev().take(4).collect();
                let last: Vec<&str> = last.into_iter().rev().collect();
                Err(format!("{}: {}", done.status, last.join(" / ")))
            }
        }
    }
}

/// The address the computer has on its network.
fn own_address() -> Result<IpAddr, String> {
    let own = || -> std::io::Result<IpAddr> {
        let from = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        from.connect("192.0.2.1:9")?; // it sends nothing
        Ok(from.local_addr()?.ip())
    };
    own().map_err(|why| format!("this computer is on no network: {why}"))
}

/// What the checks below add to their names where they see a published port as another computer does, and
/// not as a program of this one.
const SEEN: &str = if cfg!(windows) {
    ", as another computer sees it"
} else {
    ""
};

/// Says what a program of this same computer gets at `at` on Windows without what
/// [`as_another_computer`] does. It is for whoever reads the log: nothing depends on it.
fn say_on_this_computer(protocol: &str, at: SocketAddr) {
    if !cfg!(windows) {
        return;
    }
    let wait = Duration::from_secs(5);
    let any: IpAddr = match at {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let got = match protocol {
        "TCP" => TcpStream::connect_timeout(&at, wait).map(|_| ()),
        _ => UdpSocket::bind((any, 0)).and_then(|socket| {
            socket.connect(at)?;
            socket.set_read_timeout(Some(wait))?;
            socket.send(b"asked")?;
            socket.recv(&mut [0; 200]).map(|_| ())
        }),
    };
    let got = got.map_or_else(|why| format!("NOT reached: {why}"), |()| "reached".into());
    println!("== l_fr21 a program of this same computer, {protocol} {at}: {got}");
}

/// Runs `asks`, in which the test is to the distribution what another computer is. Windows drops what one
/// of its own programs sends to a program in a container at any address of the computer's. DSL has
/// `localhost` go around that and nothing else, so no program of the same computer sees how the rest is
/// published, unless an administrator lets it in, as this does.
#[cfg(windows)]
fn as_another_computer<T>(asks: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let rule = || {
        let name = dsl_host_core::container::name()?;
        dsx_process::contain::Container::open(&name)?.reachable_from_host()
    };
    let _rule = rule().map_err(|why| format!("no administrator's rule lets the test in: {why}"))?;
    asks()
}

/// The other hosts have their own programs reach a container's as other computers do.
#[cfg(not(windows))]
fn as_another_computer<T>(asks: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    asks()
}

/// What a container's server for datagrams answers a program of the host's at `at`. It may not be there
/// yet, and nobody says so of a datagram.
fn answers_at(at: SocketAddr) -> Result<String, String> {
    let any = match at {
        SocketAddr::V4(_) => IpAddr::from(Ipv4Addr::UNSPECIFIED),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let asks = || -> std::io::Result<String> {
        let socket = UdpSocket::bind((any, 0))?;
        // Only what comes from there is an answer.
        socket.connect(at)?;
        socket.set_read_timeout(Some(Duration::from_secs(1)))?;
        socket.send(b"asked")?;
        let mut said = [0; 200];
        let length = socket.recv(&mut said)?;
        Ok(String::from_utf8_lossy(&said[..length]).trim().to_owned())
    };
    let end = Instant::now() + LIMIT;
    loop {
        match asks() {
            Ok(said) => return Ok(said),
            Err(why) if Instant::now() > end => return Err(format!("{at}: {why}")),
            Err(_) => {}
        }
    }
}

/// How long a datagram takes to a container and back, one after another.
fn round_trip(at: SocketAddr) -> Result<Duration, String> {
    const TIMES: u32 = 2000;
    answers_at(at)?;
    let trips = || -> std::io::Result<Duration> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.connect(at)?;
        socket.set_read_timeout(Some(LIMIT))?;
        let mut bytes = [7; 1200];
        socket.send(&bytes)?;
        socket.recv(&mut bytes)?;
        let begin = Instant::now();
        for _ in 0..TIMES {
            socket.send(&bytes)?;
            socket.recv(&mut bytes)?;
        }
        Ok(begin.elapsed() / TIMES)
    };
    trips().map_err(|why| format!("{at}: {why}"))
}

/// What a web server of a container says to a program of the host.
fn says_at(at: SocketAddr) -> Result<String, String> {
    let asks = || -> std::io::Result<String> {
        let mut server = TcpStream::connect_timeout(&at, LIMIT)?;
        server.set_read_timeout(Some(LIMIT))?;
        server.write_all(b"GET / HTTP/1.0\r\n\r\n")?;
        let mut said = String::new();
        server.read_to_string(&mut said)?;
        Ok(said)
    };
    asks().map_err(|why| format!("{at}: {why}"))
}

/// The same from a server that has just been started: its port is Docker's from the beginning, and
/// what is behind it may not listen yet.
fn soon_at_localhost(port: u16, wanted: &str) -> Result<(), String> {
    soon_at((Ipv4Addr::LOCALHOST, port).into(), wanted)
}

fn soon_at(at: SocketAddr, wanted: &str) -> Result<(), String> {
    let end = Instant::now() + LIMIT;
    loop {
        let said = says_at(at);
        if said.as_ref().is_ok_and(|said| said.contains(wanted)) {
            return Ok(());
        }
        if Instant::now() > end {
            return Err(format!("{said:?}"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// That no program of the host gets to `port`.
fn is_shut(port: u16) -> Result<(), String> {
    let at = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    match TcpStream::connect_timeout(&at, LIMIT) {
        Err(why) if why.kind() == std::io::ErrorKind::ConnectionRefused => Ok(()),
        Err(why) => Err(format!("{at} was not refused at once: {why}")),
        Ok(_) => Err(format!("{at} answers")),
    }
}

/// That no container gets to a service of the host's own, at the address the computer has on its
/// network. It is refused, and does not wait for an answer. Nor does the computer answer an echo
/// request.
fn is_kept_from(shell: &Shell, network: &str) -> Result<(), String> {
    let address = own_address()?;
    let own = || -> std::io::Result<TcpListener> {
        let service = TcpListener::bind((address, 0))?;
        service.set_nonblocking(true)?;
        Ok(service)
    };
    let service = own().map_err(|why| format!("the host has no such service: {why}"))?;
    let at = service.local_addr().map_err(|why| why.to_string())?;
    let port = at.port();
    let begin = Instant::now();
    let said = shell.tries(
        60,
        &format!(
            "docker run --rm --network {network} busybox \
             sh -c 'nc -w 30 {address} {port} < /dev/null && echo reached || echo shut'"
        ),
    )?;
    expect(said == "shut", &said)?;
    if let Ok((_, who)) = service.accept() {
        return Err(format!("{who} reached {at}"));
    }
    let took = begin.elapsed();
    expect(
        took < Duration::from_secs(25),
        &format!("shut after {took:?}"),
    )?;
    let said = shell.tries(
        60,
        &format!(
            "docker run --rm --network {network} busybox \
             sh -c 'ping -c 1 -W 5 {address} > /dev/null && echo answered || echo shut'"
        ),
    )?;
    expect(said == "shut", &format!("an echo request: {said}"))
}

/// Runs `inside` in a container, whose output `is` to be right, where `outside` works in the
/// distribution itself: a computer that runs tests may not have such a way to the internet.
fn as_outside(
    shell: &Shell,
    outside: &str,
    inside: &str,
    is: impl FnOnce(&str) -> bool,
) -> Result<(), String> {
    if let Err(why) = shell.tries(60, outside) {
        println!("== l_fr21 not checked: the distribution has no such way out itself: {why}");
        return Ok(());
    }
    let said = shell.tries(90, inside)?;
    expect(is(&said), &said)
}

/// Installs Docker as its users do.
fn install(shell: &Shell) -> Result<(), String> {
    shell.tries(
        1200,
        r#"
mkdir -p /etc/docker
echo '{ "registry-mirrors": ["https://mirror.gcr.io"] }' > /etc/docker/daemon.json
export DEBIAN_FRONTEND=noninteractive
apt-get install --yes docker.io docker-buildx docker-compose-v2
"#,
    )?;
    Ok(())
}

/// The programs that were started while the kernel wrote `trace`, and how many processes and threads
/// were made.
fn programs_of(trace: &str) -> (Vec<&str>, usize, usize) {
    const THREAD: u64 = 0x1_0000; // CLONE_THREAD
    let value = |line: &'_ str, name: &str| -> Option<(usize, usize)> {
        let begin = line.find(name)? + name.len();
        let end = line[begin..]
            .find(' ')
            .map_or(line.len(), |length| begin + length);
        Some((begin, end))
    };
    let programs = trace
        .lines()
        .filter(|line| line.contains("sched_process_exec:"))
        .filter_map(|line| value(line, "filename=").map(|(begin, end)| &line[begin..end]))
        .collect();
    let (threads, processes): (Vec<u64>, Vec<u64>) = trace
        .lines()
        .filter(|line| line.contains("task_newtask:"))
        .filter_map(|line| {
            let (begin, end) = value(line, "clone_flags=")?;
            u64::from_str_radix(&line[begin..end], 16).ok()
        })
        .partition(|flags| flags & THREAD != 0);
    (programs, processes.len(), threads.len())
}

#[test]
fn l_fr21_what_a_container_starts_is_counted_from_the_kernels_trace() {
    let trace = "\
 dockerd-10 [001] ..... 1.0: task_newtask: pid=11 comm=dockerd clone_flags=3d0f00 oom_score_adj=0
 dockerd-10 [001] ..... 1.1: task_newtask: pid=12 comm=dockerd clone_flags=1200000 oom_score_adj=0
 runc-12 [001] ..... 1.2: sched_process_exec: filename=/usr/bin/runc pid=12 old_pid=12
";
    assert_eq!(programs_of(trace), (vec!["/usr/bin/runc"], 1, 1));
}

/// Says how long a datagram takes to a published port and back, as it goes and through Docker's own
/// program for such ports, which it would go through without a rule that leads on.
fn measure_datagrams(shell: &Shell) -> Result<(), String> {
    shell.tries(
        120,
        r#"
docker run --detach --name echoes --publish 3060:80/udp busybox udpsvd 0 80 cat > /dev/null
address=$(docker inspect --format '{{.NetworkSettings.Networks.bridge.IPAddress}}' echoes)
proxy=$(dpkg --listfiles docker.io | grep '/docker-proxy$')
"$proxy" -proto udp -host-ip 0.0.0.0 -host-port 3061 -container-ip "$address" -container-port 80 \
    < /dev/null > /dev/null 2>&1 3> /dev/null &
echo $! > proxy.pid
"#,
    )?;
    let at = |port| round_trip((Ipv4Addr::LOCALHOST, port).into());
    let (straight, through) = (at(3060), at(3061));
    println!(
        "== l_fr21 measured: a datagram of 1200 bytes to a container and back: {straight:?} by the \
         rule, {through:?} through docker-proxy"
    );
    shell.tries(
        60,
        "kill $(cat proxy.pid) || true; docker rm --force echoes > /dev/null",
    )?;
    straight?;
    through.map(|_| ())
}

/// Says how long a container takes to run and to end, and what is started for it.
fn measure(shell: &Shell) -> Result<(), String> {
    let times = shell.tries(
        300,
        r#"
for turn in 1 2 3 4 5; do
    begin=$(date +%s%N)
    docker run --rm busybox /bin/true
    echo $(( ($(date +%s%N) - begin) / 1000000 ))
done
"#,
    )?;
    let times: Vec<&str> = times.lines().collect();
    println!(
        "== l_fr21 measured: docker run --rm busybox /bin/true, one after another: {times:?} ms"
    );
    // What the steps of it take, and how much of that is work and how much the kernel's waits for all
    // its processors (RCU), which it can also hurry.
    let steps = shell.tries(
        600,
        r#"
now() { date +%s%N; }
busy() { sed -n 's/^usage_usec //p' /sys/fs/cgroup/cpu.stat; }
ten() {
    what=$1 begin=$(now) had=$(busy)
    shift
    for turn in 1 2 3 4 5 6 7 8 9 10; do "$@" > /dev/null 2>&1 || true; done
    echo "$what: $(( ($(now) - begin) / 10000 )) us, of processors $(( ($(busy) - had) / 10 )) us"
}
layers() { mount -t overlay overlay -o lowerdir=/etc:/usr /mnt; umount /mnt; }
pair() { ip link add dsl-a type veth peer name dsl-b; ip link delete dsl-a; }
group() { mkdir /sys/fs/cgroup/dsl-step; rmdir /sys/fs/cgroup/dsl-step; }
rules() { iptables -N DSL-STEP; iptables -X DSL-STEP; }
all() {
    ten "$1 /bin/true" /bin/true
    ten "$1 runc --version" runc --version
    ten "$1 containerd-shim-runc-v2 -v" containerd-shim-runc-v2 -v
    ten "$1 docker --version" docker --version
    ten "$1 docker version" docker version
    ten "$1 iptables --version" iptables --version
    ten "$1 an iptables chain made and deleted" rules
    ten "$1 a network namespace" unshare --net /bin/true
    ten "$1 the namespaces of a container" unshare --net --mount --pid --ipc --uts --fork /bin/true
    ten "$1 a veth pair" pair
    ten "$1 an overlay" layers
    ten "$1 a cgroup" group
    ten "$1 docker run" docker run --rm busybox /bin/true
    ten "$1 docker run on the host network" docker run --rm --network host busybox /bin/true
}
all 'as it is,'
# The distribution's own is for reading alone, as in any container of systemd's.
hurry() { unshare --mount sh -c "mount -t sysfs sysfs /mnt && echo $1 > /mnt/kernel/rcu_expedited"; }
hurry 1
all 'RCU hurried,'
hurry 0
"#,
    )?;
    println!("== l_fr21 measured, ten times each:\n{steps}");
    let trace = shell.tries(
        120,
        r#"
cd /sys/kernel/tracing
[ -e trace ] || mount -t tracefs tracefs .
echo 256 > buffer_size_kb
echo > trace
echo 1 > events/task/task_newtask/enable
echo 1 > events/sched/sched_process_exec/enable
echo 1 > events/sched/sched_process_exit/enable
echo 1 > tracing_on
docker run --rm busybox /bin/true > /dev/null
echo 0 > tracing_on
echo 0 > events/enable
cat trace
"#,
    )?;
    let (programs, processes, threads) = programs_of(&trace);
    println!(
        "== l_fr21 measured: one such container makes {processes} processes and {threads} threads, \
         and starts {} programs: {programs:#?}",
        programs.len()
    );
    expect(!programs.is_empty(), "nothing in the kernel's trace")
}

/// Runs a container so often that one which takes very long among many is seen. What runs in the
/// distribution is written as soon as one has taken 10 s: its busy threads, where in the kernel they are
/// and which calls the busiest program makes. What the host says of a processor of the kernel that
/// stands still is a failure whatever the container took: after 42 s of that a program is ended.
fn none_takes_long(shell: &Shell) -> Result<(), String> {
    let said = shell.tries(
        900,
        r#"
looks() {
    sleep 10
    echo "== after 10 s:"
    timeout -s KILL 10 top -b -H -d 2 -n 2 -w 160 | awk '/^top/ { turn++ } turn == 2' | head -n 30
    for thread in /proc/[0-9]*/task/[0-9]*; do
        case "$(sed 's/.*) //' "$thread/stat" 2> /dev/null)" in
            R* | D*) echo "$thread: $(timeout 2 cat "$thread/comm" "$thread/syscall" "$thread/stack")" ;;
        esac
    done
    busiest=$(timeout -s KILL 10 top -b -d 2 -n 2 -w 160 | awk '/^top/ { turn++; row = 0 }
        turn == 2 && row { print $1; exit } / PID / { row = 1 }')
    echo "== the calls of $busiest, $(cat "/proc/$busiest/comm"), in 3 s:"
    timeout -s KILL 10 timeout 3 strace -f -c -p "$busiest" 2>&1 | head -n 30
    dmesg | tail -n 40
}
slow=0
for turn in $(seq 120); do
    network=bridge
    [ $((turn % 2)) = 1 ] || network=host
    looks > looked 2>&1 &
    look=$!
    begin=$(date +%s%N) code=0
    docker run --rm --network "$network" busybox /bin/true > ran 2>&1 || code=$?
    took=$(( ($(date +%s%N) - begin) / 1000000 ))
    kill "$look" 2> /dev/null || true
    [ "$took" -ge 10000 ] || [ "$code" != 0 ] || continue
    echo "container $turn, on the network $network, took $took ms and ended with $code:"
    cat ran looked
    slow=$((slow + 1))
    [ "$slow" -lt 2 ] || break
done
"#,
    )?;
    let log = shell.log();
    let stood: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("stands still") || line.contains("and is ended"))
        .collect();
    if stood.is_empty() && said.is_empty() {
        return Ok(());
    }
    Err(format!("the host says {stood:#?}\n{said}"))
}

#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr21_docker_from_the_distributions_packages_works_as_in_wsl() {
    let mut shell = shell("docker");
    shell.say_faults();
    shell.update();
    let (shared, shared_at) = shell.share("docker-shared");
    let mut checks = Checks::default();
    checks.check(
        "docker is installed from the distribution's packages",
        || install(&shell),
    );
    checks.check("docker runs once it is installed", || {
        shell.tries(120, "systemctl is-active docker.service; docker version")?;
        Ok(())
    });
    if !checks.failed.is_empty() {
        shell.look_around();
        panic!("there is no Docker to check: {:#?}", checks.failed);
    }
    // For a failure below to be read from. What the list of Docker's own names is no failure here.
    let _ = shell.tries(
        120,
        r#"
docker info
list=$(dpkg --listfiles docker.io | grep 'check-config.sh$' || true)
[ -z "$list" ] || sh "$list" || true
iptables --version
iptables -t nat --list-rules
ip address
"#,
    );

    checks.check("layers are the kernel's, not copies", || {
        let said = shell.tries(60, "docker info --format '{{.Driver}}'")?;
        expect(matches!(said.as_str(), "overlay2" | "overlayfs"), &said)
    });
    checks.check(
        "systemd has the containers' control groups, of version 2",
        || {
            let asks = "docker info --format '{{.CgroupDriver}} {{.CgroupVersion}}'";
            let said = shell.tries(60, asks)?;
            expect(said == "systemd 2", &said)
        },
    );
    checks.check("hello-world", || {
        let said = shell.tries(180, "docker run --rm hello-world")?;
        expect(said.contains("Hello from Docker!"), &said)
    });
    checks.check("a command's output, input and exit code", || {
        let said = shell.tries(
            180,
            r#"
docker run --rm busybox echo out
echo in | docker run --rm --interactive busybox cat
code=0; docker run --rm busybox sh -c 'exit 7' || code=$?
echo $code
"#,
        )?;
        expect(said == "out\nin\n7", &said)
    });
    checks.check("a terminal", || {
        let said = shell.tries(60, "docker run --rm --tty busybox tty")?;
        expect(said.starts_with("/dev/pts/"), &said)
    });
    checks.check("iptables in both of its forms", || {
        let said = shell.tries(
            60,
            "iptables-nft -t nat -S > /dev/null; iptables-legacy -t nat -S; ip6tables-legacy -S",
        )?;
        expect(said.contains("-P PREROUTING ACCEPT"), &said)
    });
    checks.check("a container has its own filter of system calls", || {
        let said = shell.tries(
            60,
            "docker run --rm busybox grep Seccomp: /proc/self/status",
        )?;
        expect(said.ends_with('2'), &said)
    });
    checks.check("a container has only the devices it is given", || {
        let said = shell.tries(
            120,
            r#"
opens='mknod /tmp/fuse c 10 229; if true < /tmp/fuse; then echo open; else echo shut; fi'
docker run --rm busybox sh -c "$opens"
docker run --rm --device /dev/fuse busybox sh -c "$opens"
"#,
        )?;
        expect(said == "shut\nopen", &said)
    });
    checks.check("an image is built, with a program run on the way", || {
        let said = shell.tries(
            300,
            r#"
mkdir -p build && cd build
echo copied > file
cat > Dockerfile <<'END'
FROM busybox
COPY file /file
RUN echo ran-$(cat /file) > /made && adduser -D somebody
USER somebody
CMD cat /made && id -un
END
docker build --tag dsl-built .
docker run --rm dsl-built | tail -n 2
"#,
        )?;
        expect(said.ends_with("ran-copied\nsomebody"), &said)
    });

    checks.check("a published port is at the host's localhost", || {
        shell.tries(
            120,
            r#"
docker run --detach --name published --publish 3050:80 busybox sh -c "$(says published)"
docker run --detach --name local --publish 127.0.0.1:3052:80 busybox sh -c "$(says local)"
docker run --detach --name unpublished busybox sh -c "$(says unpublished 3051)"
"#,
        )?;
        soon_at_localhost(3050, "published")?;
        soon_at_localhost(3052, "local")
    });
    checks.check("a container knows who comes to its published port", || {
        shell.tries(
            120,
            r#"
docker run --detach --name whose --publish 3055:80 busybox \
    sh -c 'mkdir /www && echo whose > /www/index.html && exec httpd -f -v -p 80 -h /www'
"#,
        )?;
        soon_at_localhost(3055, "whose")?;
        // Docker's own program between them would come from the network's own address.
        let said = shell.tries(
            60,
            r#"
docker inspect --format '{{.NetworkSettings.Networks.bridge.Gateway}}' whose
until docker logs whose 2>&1 | grep response:200; do sleep 0.1; done
docker rm --force whose > /dev/null
"#,
        )?;
        let (gateway, log) = said.split_once('\n').unwrap_or_default();
        expect(!gateway.is_empty() && !log.contains(gateway), &said)
    });
    checks.check("a published port for datagrams", || {
        shell.tries(
            120,
            r#"
docker run --detach --name datagrams --publish 3056:80/udp busybox \
    udpsvd 0 80 sh -c 'echo "$(dd bs=2000 count=1 2> /dev/null) $UDPREMOTEADDR"'
"#,
        )?;
        let gateway = shell.tries(
            60,
            "docker inspect --format '{{.NetworkSettings.Networks.bridge.Gateway}}' datagrams",
        )?;
        // Each has its answer from where it asked, and the container knows who it is.
        let answers = |address: IpAddr| {
            let said = answers_at((address, 3056).into())?;
            let knows = said.starts_with("asked ") && !said.contains(&format!(" {gateway}:"));
            expect(knows, &said)
        };
        answers(Ipv4Addr::LOCALHOST.into())?;
        let own = own_address()?;
        as_another_computer(|| answers(own))?;
        say_on_this_computer("UDP", (own, 3056).into());
        shell.tries(60, "docker rm --force datagrams")?;
        Ok(())
    });
    checks.check("many programs at one published port for datagrams", || {
        // A server of names, which answers everybody from one socket. All ask it before any reads its
        // answer.
        const PROGRAMS: u16 = 100;
        shell.tries(
            120,
            r#"docker run --detach --name many --publish 3059:53/udp busybox sh -c '
    echo "one.test 192.0.2.7" > /names
    exec dnsd -c /names'"#,
        )?;
        let at = SocketAddr::from((Ipv4Addr::LOCALHOST, 3059));
        let asks = |number: u16| -> std::io::Result<UdpSocket> {
            let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
            socket.connect(at)?;
            // The question's number, that it is one question, and the address of `one.test`.
            let mut question = number.to_be_bytes().to_vec();
            question.extend(b"\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00");
            question.extend(b"\x03one\x04test\x00\x00\x01\x00\x01");
            socket.send(&question)?;
            Ok(socket)
        };
        // An answer has the question's number at its start and the address at its end.
        let answered = |number: u16, socket: &UdpSocket, wait: Duration| {
            let mut said = [0; 200];
            socket
                .set_read_timeout(Some(wait.max(Duration::from_millis(1))))
                .and_then(|()| socket.recv(&mut said))
                .is_ok_and(|length| {
                    said.starts_with(&number.to_be_bytes())
                        && said[..length].ends_with(&[192, 0, 2, 7])
                })
        };
        let without = || {
            let end = Instant::now() + LIMIT;
            while !asks(0).is_ok_and(|socket| answered(0, &socket, Duration::from_secs(1))) {
                expect(Instant::now() < end, &format!("{at} answers nobody"))?;
            }
            let programs = (1..=PROGRAMS)
                .map(|number| asks(number).map(|socket| (number, socket)))
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(|why| format!("{at}: {why}"))?;
            let end = Instant::now() + LIMIT;
            let mut without = Vec::new();
            for (number, socket) in &programs {
                if !answered(
                    *number,
                    socket,
                    end.saturating_duration_since(Instant::now()),
                ) {
                    without.push(*number);
                }
            }
            Ok::<_, String>(without)
        };
        let without = without();
        shell.tries(60, "docker logs many; docker rm --force many")?;
        let without = without?;
        expect(
            without.is_empty(),
            &format!("no answer to {without:?} of {PROGRAMS}"),
        )
    });
    let name = format!("a port published at one address of the computer's{SEEN}");
    checks.check(&name, || {
        let address = own_address()?;
        shell.tries(
            120,
            &format!(
                r#"
docker run --detach --name one --publish {address}:3057:80 --publish {address}:3057:80/udp busybox sh -c '
    mkdir /www && echo one > /www/index.html
    udpsvd 0 80 sh -c "dd bs=2000 count=1 2> /dev/null; echo \ \$UDPREMOTEADDR" &
    exec httpd -f -v -p 80 -h /www'
"#
            ),
        )?;
        let answered = as_another_computer(|| {
            soon_at((address, 3057).into(), "one")?;
            answers_at((address, 3057).into())
        })?;
        for protocol in ["TCP", "UDP"] {
            say_on_this_computer(protocol, (address, 3057).into());
        }
        let said = shell.tries(
            60,
            r#"
docker inspect --format '{{.NetworkSettings.Networks.bridge.Gateway}}' one
until docker logs one 2>&1 | grep response:200; do sleep 0.1; done
docker rm --force one > /dev/null
"#,
        )?;
        let (gateway, log) = said.split_once('\n').unwrap_or_default();
        expect(!gateway.is_empty() && !log.contains(gateway), &said)?;
        expect(answered.starts_with("asked"), &answered)
    });
    checks.check("a published port at IPv6's localhost, and for datagrams", || {
        shell.tries(
            120,
            r#"
docker network create --ipv6 --subnet fd00:d52::/64 dsl-sixth > /dev/null
docker run --detach --name sixth --network dsl-sixth --publish 3058:80 --publish 3058:80/udp busybox \
    sh -c "udpsvd :: 80 cat & $(says sixth)"
"#,
        )?;
        let at = SocketAddr::from((Ipv6Addr::LOCALHOST, 3058));
        let said = soon_at(at, "sixth").and_then(|()| answers_at(at));
        shell.tries(60, "docker rm --force sixth; docker network rm dsl-sixth")?;
        let said = said?;
        expect(said == "asked", &said)
    });
    checks.check("a port that is not published is not there", || {
        // The server answers in the distribution, at the container's own address and no other.
        let said = shell.tries(
            60,
            r#"
address=$(docker inspect --format '{{.NetworkSettings.Networks.bridge.IPAddress}}' unpublished)
curl --silent --show-error --max-time 20 "http://$address:3051/"
"#,
        )?;
        expect(said == "unpublished", &said)?;
        is_shut(3051)
    });
    checks.check(
        "a program in a running container, and what the container said",
        || {
            let said = shell.tries(
                120,
                r#"
docker exec published cat /www/index.html
docker run --name speaks busybox echo said > /dev/null
docker logs speaks
docker rm speaks > /dev/null
"#,
            )?;
            expect(said == "published\nsaid", &said)
        },
    );
    checks.check("a port is shut when its container is gone", || {
        shell.tries(120, "docker rm --force published local unpublished")?;
        is_shut(3050)?;
        is_shut(3052)
    });

    checks.check("containers of a network find each other by name", || {
        let said = shell.tries(
            180,
            r#"
docker network create dsl-net > /dev/null
docker run --detach --name server --network dsl-net busybox sh -c "$(says by-name)" > /dev/null
docker run --rm --network dsl-net busybox sh -c "$(asks http://server/)"
"#,
        )?;
        expect(said == "by-name", &said)
    });
    checks.check("a container of another network does not reach them", || {
        let said = shell.tries(
            120,
            r#"
address=$(docker inspect --format '{{index .NetworkSettings.Networks "dsl-net" "IPAddress"}}' server)
docker run --rm busybox sh -c "wget -q -T 5 -O - http://$address/ || echo shut"
"#,
        );
        shell.tries(60, "docker rm --force server; docker network rm dsl-net")?;
        let said = said?;
        expect(said == "shut", &said)
    });

    // Each network has its own way out and its own resolver: Docker's answers in one a user made.
    for network in ["bridge", "dsl-out"] {
        if network != "bridge" {
            let _ = shell.tries(60, &format!("docker network create {network}"));
        }
        let run = format!("docker run --rm --network {network} busybox");
        checks.internet(
            &shell,
            &format!("an address of the internet, from {network}"),
            || {
                let asks =
                    r"printf 'HEAD / HTTP/1.0\r\nHost: 1.1.1.1\r\n\r\n' | nc -w 20 1.1.1.1 80";
                let said = shell.tries(60, &format!("{run} sh -c \"{asks}\""))?;
                expect(said.starts_with("HTTP/"), &said)
            },
        );
        checks.internet(
            &shell,
            &format!("a name of the internet, from {network}"),
            || {
                let said =
                    shell.tries(60, &format!("{run} nslookup -type=a archive.ubuntu.com"))?;
                expect(said.contains("Name:"), &said)
            },
        );
        checks.internet(
            &shell,
            &format!("a file of the internet, from {network}"),
            || {
                let page = "http://archive.ubuntu.com/ubuntu/dists/noble/Release";
                let said =
                    shell.tries(60, &format!("{run} wget -q -T 20 -O - {page} | head -n 1"))?;
                expect(said == "Origin: Ubuntu", &said)
            },
        );
        checks.internet(
            &shell,
            &format!("many bytes of the internet, from {network}"),
            || {
                // As many come as the server said, and each as it was.
                let said = shell.tries(
                    180,
                    &format!(
                        r#"{run} sh -c '
    from=http://archive.ubuntu.com/ubuntu/dists/noble
    file=main/binary-amd64/Packages.gz
    wget -q -T 20 -O /release $from/Release
    wget -q -T 60 -O /file $from/$file
    sum=$(sha256sum /file | cut -d " " -f 1)
    grep -q "^ $sum .* $file$" /release && echo whole'"#
                    ),
                )?;
                expect(said == "whole", &said)
            },
        );
        checks.check(&format!("the host's own services, from {network}"), || {
            is_kept_from(&shell, network)
        });
    }
    checks.internet(&shell, "datagrams to the internet and back", || {
        as_outside(
            &shell,
            r#"
bash -c 'exec 3<> /dev/udp/ntp.ubuntu.com/123
printf "\x1b%047d" 0 | tr 0 "\000" >&3
[ "$(timeout 10 head -c 48 <&3 | wc -c)" = 48 ]'
"#,
            // It asks as long as it runs, also with `-q`, which waits for a clock that `-w` has it leave.
            r#"
docker run --rm --network dsl-out busybox sh -c '
    mkfifo /said
    ntpd -n -d -w -p ntp.ubuntu.com > /said 2>&1 &
    timeout 30 grep -m 1 "reply from" /said'
"#,
            |said| said.contains("reply from"),
        )
    });
    checks.check("ping, and who is on the way", || {
        as_outside(
            &shell,
            "ping -c 1 -W 10 1.1.1.1",
            r#"
docker run --rm --network dsl-out busybox ping -c 2 -W 10 1.1.1.1
docker run --rm --network dsl-out busybox ping -c 1 -W 5 -t 2 1.1.1.1 || true
"#,
            |said| said.contains("2 packets received"),
        )
    });
    checks.check("IPv6", || {
        as_outside(
            &shell,
            "curl --silent --head --max-time 20 'http://[2606:4700:4700::1111]/'",
            r#"
docker network create --ipv6 --subnet fd00:d51::/64 dsl-six > /dev/null
docker run --rm --network dsl-six busybox sh -c \
    "printf 'HEAD / HTTP/1.0\r\n\r\n' | nc -w 20 2606:4700:4700::1111 80"
"#,
            |said| said.starts_with("HTTP/"),
        )
    });
    let _ = shell.tries(60, "docker network rm dsl-six");
    checks.check("a network that is internal has no way out", || {
        let said = shell.tries(
            120,
            r#"
docker network create --internal dsl-in > /dev/null
in="docker run --rm --network dsl-in busybox"
$in sh -c 'nc -w 5 1.1.1.1 80 < /dev/null && echo out || echo shut'
$in sh -c 'nslookup -type=a archive.ubuntu.com > /dev/null 2>&1 && echo named || echo unnamed'
"#,
        );
        shell.tries(60, "docker network rm dsl-in")?;
        let said = said?;
        expect(said == "shut\nunnamed", &said)
    });
    let _ = shell.tries(60, "docker network rm dsl-out");
    checks.internet(&shell, "a build fetches from the internet", || {
        let said = shell.tries(
            180,
            r#"
mkdir -p fetch && cd fetch
cat > Dockerfile <<'END'
FROM busybox
RUN wget -T 20 -O /got http://archive.ubuntu.com/ubuntu/dists/noble/Release
CMD head -n 1 /got
END
docker build --tag dsl-fetched .
docker run --rm dsl-fetched
"#,
        )?;
        expect(said.ends_with("Origin: Ubuntu"), &said)
    });

    checks.check("a volume keeps its files", || {
        let said = shell.tries(
            120,
            r#"
docker volume create dsl-kept > /dev/null
docker run --rm --volume dsl-kept:/kept busybox sh -c 'echo kept > /kept/file && sync /kept/file'
docker run --rm --volume dsl-kept:/kept busybox cat /kept/file
docker volume rm dsl-kept > /dev/null
"#,
        )?;
        expect(said == "kept", &said)
    });
    checks.check("a folder of the distribution's", || {
        let said = shell.tries(
            120,
            r#"
mkdir -p bound && echo outside > bound/file
docker run --rm --volume "$PWD/bound:/bound" busybox sh -c 'cat /bound/file; echo inside > /bound/file'
cat bound/file
docker run --rm --volume /:/all:ro,rslave busybox grep '^ID=' /all/etc/os-release
"#,
        )?;
        expect(said.starts_with("outside\ninside\nID="), &said)
    });
    checks.check("a folder of the host's", || {
        std::fs::write(shared.join("host"), "host").unwrap();
        let said = shell.tries(
            60,
            &format!(
                "docker run --rm --volume '{shared_at}:/shared' busybox \
                 sh -c 'cat /shared/host; echo guest > /shared/guest'"
            ),
        )?;
        expect(said == "host", &said)?;
        let wrote = std::fs::read_to_string(shared.join("guest")).unwrap_or_default();
        expect(wrote.trim() == "guest", &wrote)
    });

    checks.check("a limit of memory", || {
        // `tail` keeps the whole of a line that has no end.
        let said = shell.tries(
            120,
            r#"
docker run --rm --memory 32m busybox sh -c '
    cat /sys/fs/cgroup/memory.max
    head -c 256m /dev/zero | tail -n 1 | wc -c > /dev/null
    grep "^oom_kill " /sys/fs/cgroup/memory.events' || {
    code=$?
    # Whom the kernel ended, and what the memory was used for then.
    dmesg | grep -A 60 'invoked oom-killer' | tail -n 200
    exit $code
}
"#,
        )?;
        let mut lines = said.lines();
        expect(lines.next() == Some("33554432"), &said)?;
        let killed = lines.next().and_then(|line| line.split(' ').nth(1));
        expect(killed.is_some_and(|killed| killed != "0"), &said)
    });
    checks.check("a limit of processor time", || {
        let said = shell.tries(
            120,
            r#"
docker run --rm --cpus 0.5 busybox sh -c '
    timeout 4 sh -c "while :; do :; done"
    cat /sys/fs/cgroup/cpu.stat'
"#,
        )?;
        let of = |name: &str| -> u64 {
            let line = said.lines().find_map(|line| line.strip_prefix(name));
            line.and_then(|line| line.trim().parse().ok()).unwrap_or(0)
        };
        // Four seconds of one processor, of which it may have half.
        let used = of("usage_usec ");
        expect(
            of("nr_throttled ") > 0 && (1..2_800_000).contains(&used),
            &said,
        )
    });
    checks.check(
        "a limit of processor time for a container that runs",
        || {
            let said = shell.tries(
                120,
                r#"
docker run --detach --name spins busybox sh -c 'while :; do :; done' > /dev/null
docker update --cpus 0.5 spins > /dev/null
used() { docker exec spins sed -n 's/^usage_usec //p' /sys/fs/cgroup/cpu.stat; }
begin=$(date +%s%N) had=$(used)
sleep 4
echo $(( ($(used) - had) * 100000 / ($(date +%s%N) - begin) ))
docker rm --force spins > /dev/null
"#,
            )?;
            // In hundredths of a processor.
            let used: u64 = said.trim().parse().map_err(|_| said.clone())?;
            expect((20..=65).contains(&used), &said)
        },
    );
    checks.check("a limit of processes", || {
        let said = shell.tries(
            60,
            r#"docker run --rm --pids-limit 20 busybox sh -c '
    cat /sys/fs/cgroup/pids.max
    for i in $(seq 40); do sleep 5 & done' 2>&1 || true"#,
        )?;
        let holds = said.starts_with("20\n") && said.contains("can't fork");
        expect(holds, &said)
    });

    checks.check("stop tells the program, and gives its exit code", || {
        let said = shell.tries(
            120,
            r#"
docker run --detach --name stops busybox \
    sh -c 'trap "echo told; exit 3" TERM; echo ready; while :; do sleep 0.1; done' > /dev/null
until [ "$(docker logs stops)" = ready ]; do sleep 0.1; done
docker stop --time 30 stops > /dev/null
docker logs stops
docker inspect --format '{{.State.ExitCode}}' stops
docker rm stops > /dev/null
"#,
        )?;
        expect(said == "ready\ntold\n3", &said)
    });
    checks.check(
        "a container that fails starts again as often as it may",
        || {
            let said = shell.tries(
                120,
                r#"
docker run --detach --name fails --restart on-failure:2 busybox false > /dev/null
until [ "$(docker inspect --format '{{.State.Status}}' fails)" = exited ]; do sleep 0.1; done
docker inspect --format '{{.RestartCount}}' fails
docker rm fails > /dev/null
"#,
            )?;
            expect(said == "2", &said)
        },
    );
    checks.check("docker compose", || {
        shell.tries(
            300,
            r#"
mkdir -p composed && cd composed
cat > compose.yaml <<'END'
services:
  web:
    image: busybox
    command: sh -c "mkdir /www && echo composed > /www/index.html && exec httpd -f -p 80 -h /www"
    ports: ["3053:80"]
    volumes: ["kept:/kept"]
    healthcheck:
      test: wget -q -O - http://127.0.0.1/
      interval: 1s
      retries: 30
  asks:
    image: busybox
    depends_on: { web: { condition: service_healthy } }
    command: wget -q -T 20 -O - http://web/
volumes: { kept: {} }
END
docker compose up --detach --wait web
docker compose run --rm asks | grep composed
"#,
        )?;
        let reached = soon_at_localhost(3053, "composed");
        shell.tries(120, "cd composed && docker compose down --volumes")?;
        reached?;
        is_shut(3053)
    });

    checks.check("how long a container takes", || measure(&shell));
    // Seen on Linux alone, where a container also takes the least.
    if cfg!(target_os = "linux") {
        checks.check("no container of many takes very long", || {
            none_takes_long(&shell)
        });
    }
    checks.check("how long a datagram takes", || measure_datagrams(&shell));

    checks.check(
        "a container that is to run always is back with the distribution",
        || {
            shell.tries(
                120,
                "docker run --detach --name stays --restart always --publish 3054:80 busybox \
             sh -c \"$(says stays)\"",
            )?;
            soon_at_localhost(3054, "stays")?;
            say_what_was_lost(&shell);
            shell.power_off();
            // Of a run that says how each process started there are thousands of lines.
            let log = shell.log();
            println!("== dsl.log until here");
            for line in log.lines() {
                if !line.starts_with("guest process started in ") {
                    println!("{line}");
                }
            }
            shell.tries(
                180,
                "until [ \"$(docker inspect --format '{{.State.Running}}' stays)\" = true ]; \
             do sleep 0.2; done",
            )?;
            soon_at_localhost(3054, "stays")
        },
    );
    checks.check("nothing is left of a container that is gone", || {
        shell.tries(
            180,
            r#"
docker rm --force --volumes $(docker ps --all --quiet)
left() {
    docker ps --all --quiet
    findmnt --noheadings --list --types overlay --output TARGET | grep -vx / || true
    ls /sys/class/net | grep ^veth || true
    pgrep --list-full 'containerd-shim|docker-proxy|runc' || true
    find /sys/fs/cgroup -name 'docker-*.scope'
}
for turn in $(seq 100); do [ -n "$(left)" ] || exit 0; sleep 0.1; done
left >&2
exit 1
"#,
        )?;
        is_shut(3054)
    });
    checks.check("a tarball of the distribution has Docker's too", || {
        // A layer that lacks a file of the one below, a container that deleted another, and a volume.
        shell.tries(
            300,
            r#"
printf 'FROM busybox\nRUN rm /etc/shadow && echo built > /built\n' | docker build --tag comes-along -
docker run --name left --volume kept:/kept comes-along \
    sh -c 'rm /etc/group && echo own > /own && echo volume > /kept/file'"#,
        )?;
        let file = shell.state.join("docker.tar");
        let file = file.to_str().ok_or("the state's folder has no name")?;
        for words in [
            &["export", &shell.id, file, "--stop"][..],
            &["import", "copied", file],
        ] {
            if !tarballs::dsl(&shell, words).status.success() {
                return Err(format!("dsl {words:?} failed"));
            }
        }
        std::fs::remove_file(file).map_err(|why| why.to_string())?;
        shell.id = "copied".to_owned();
        let looks = r#"
until docker info > /dev/null 2>&1; do sleep 0.2; done
[ "$(docker info --format '{{.Driver}}')" != vfs ]
[ "$(docker run --rm comes-along sh -c 'ls /etc/shadow || cat /built' 2> /dev/null)" = built ]
docker start left
docker commit left as-it-was
[ "$(docker run --rm --volume kept:/kept as-it-was \
    sh -c 'ls /etc/group || cat /own /kept/file' 2> /dev/null | xargs)" = 'own volume' ]"#;
        shell.tries(300, looks)?;
        // The start after that has the host delete what they were copied from.
        shell.power_off();
        shell.tries(300, looks).map(drop)
    });

    if !checks.failed.is_empty() {
        let _ = shell.tries(60, "journalctl --no-pager --unit docker --unit containerd");
        shell.look_around();
        panic!(
            "{} checks failed: {:#?}",
            checks.failed.len(),
            checks.failed
        );
    }
}
