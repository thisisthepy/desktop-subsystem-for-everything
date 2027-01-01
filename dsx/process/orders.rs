//! What the service that started a guest's kernel has it do while it runs. Each order is one line on
//! the input of the kernel's program, which the service holds the other end of: nothing else is
//! kept for it, and the kernel's process wakes only when one comes.

use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::priority::Speed;

pub use crate::exit_code as code;

/// How far a guest that nobody looks at has come to rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Quiet {
    /// It goes on with something, and is said to rest once that is over.
    Soon,
    /// It is done with what it did.
    Rests,
}

/// One order, and the line that says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Order {
    /// The guest's programs rest, each where it is, until [`Order::GoOn`].
    Rest,
    GoOn,
    /// No process of the guest holds a page of a file that it only reads, until it touches it
    /// again, and the kernel's process gives back what it does not use. Once the guest rests, what its
    /// processes have of their own is put away too ([`Quiet`]).
    LetGo(Quiet),
    /// The guest works this fast from now on.
    Work(Speed),
    /// The user opened the app whose processes go by this name, or without one a program that runs
    /// from every other's: its process is made while the guest hears of it, if none runs.
    Opens(Option<String>),
    /// The guest shuts itself down, as at the end of the input with `--power-button`, but with the
    /// input there for [`Order::End`].
    PowerOff,
    /// The kernel writes what it holds to its disks and powers off by itself, as the guest did not.
    End,
}

impl Order {
    /// The line, with its end.
    pub fn line(&self) -> String {
        match self {
            Order::Rest => "rest\n".to_owned(),
            Order::GoOn => "go on\n".to_owned(),
            Order::LetGo(Quiet::Soon) => "let go before resting\n".to_owned(),
            Order::LetGo(Quiet::Rests) => "let go\n".to_owned(),
            Order::Work(speed) => format!("work {}\n", speed.name()),
            Order::Opens(None) => "opens\n".to_owned(),
            Order::Opens(Some(name)) => format!("opens {name}\n"),
            Order::PowerOff => "power off\n".to_owned(),
            Order::End => "end\n".to_owned(),
        }
    }

    /// The order a line says, with its end or without.
    pub fn parse(line: &str) -> Option<Order> {
        match line.trim_end_matches(['\r', '\n']) {
            "rest" => Some(Order::Rest),
            "go on" => Some(Order::GoOn),
            "let go before resting" => Some(Order::LetGo(Quiet::Soon)),
            "let go" => Some(Order::LetGo(Quiet::Rests)),
            "power off" => Some(Order::PowerOff),
            "end" => Some(Order::End),
            "opens" => Some(Order::Opens(None)),
            line => match line.split_once(' ')? {
                ("work", speed) => Speed::parse(speed).map(Order::Work),
                ("opens", name) if !name.is_empty() => Some(Order::Opens(Some(name.to_owned()))),
                _ => None,
            },
        }
    }
}

/// The input of the kernel's program while it runs, which every clone writes to: each line is an
/// order, and its end is the machine's power button (`--orders`, `--power-button`).
#[derive(Clone, Default)]
pub struct KernelOrders(Arc<Mutex<Option<Box<dyn Write + Send>>>>);

impl KernelOrders {
    fn lock(&self) -> MutexGuard<'_, Option<Box<dyn Write + Send>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A kernel starts that reads `input`.
    pub fn begin(&self, input: impl Write + Send + 'static) {
        *self.lock() = Some(Box::new(input));
    }

    /// Ends the input: a kernel that still runs has the guest shut down, as a VM's shutdown driver
    /// does. Says whether there was one.
    pub fn end(&self) -> bool {
        self.lock().take().is_some()
    }

    fn give(&self, order: Order) -> Result<(), String> {
        let mut input = self.lock();
        let input = input.as_mut().ok_or("the guest's kernel does not run")?;
        (input.write_all(order.line().as_bytes()))
            .and_then(|()| input.flush())
            .map_err(|why| format!("the guest's kernel does not take orders: {why}"))
    }

    /// Has the guest shut itself down, as a VM's shutdown driver does. The input stays there for
    /// [`KernelOrders::write_and_end`].
    pub fn power_off(&self) -> Result<(), String> {
        self.give(Order::PowerOff)
    }

    /// Has the kernel write what it holds to its disks and power off by itself.
    pub fn write_and_end(&self) -> Result<(), String> {
        self.give(Order::End)
    }

    /// Has every program of the guest rest where it is.
    pub fn freeze(&self) -> Result<(), String> {
        self.give(Order::Rest)
    }

    /// Lets them go on.
    pub fn thaw(&self) -> Result<(), String> {
        self.give(Order::GoOn)
    }

    /// Has no process of the guest hold a page of a file it only reads, until it touches it again,
    /// and the kernel's process give back what it does not use: the guest rests, so what its processes have
    /// of their own is put away too.
    pub fn let_go(&self) -> Result<(), String> {
        self.give(Order::LetGo(Quiet::Rests))
    }

    /// As [`KernelOrders::let_go`], for a guest that still goes on with something and is said to rest once
    /// that is over: its processes keep what they have of their own until then.
    pub fn let_go_before_resting(&self) -> Result<(), String> {
        self.give(Order::LetGo(Quiet::Soon))
    }

    /// The user opened `app`: the kernel's process makes the app's process while the guest hears of
    /// it. An order is one line, so `app` is refused when it is no name of an app's.
    pub fn opens(&self, app: &str) -> Result<(), String> {
        if app.is_empty() || app.contains(|it: char| it.is_control() || it.is_whitespace()) {
            return Err("that is no name of an app's".to_owned());
        }
        self.give(Order::Opens(Some(app.to_owned())))
    }

    /// The user opened an app in a guest whose processes go by no name: as [`KernelOrders::opens`], for the
    /// program that every process of the guest runs from.
    pub fn opens_one(&self) -> Result<(), String> {
        self.give(Order::Opens(None))
    }

    /// Has the guest work at `speed`, by the priority the host gives its processes.
    pub fn work(&self, speed: Speed) -> Result<(), String> {
        self.give(Order::Work(speed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What was written to a kernel's input.
    #[derive(Clone, Default)]
    struct Input(Arc<Mutex<Vec<u8>>>);

    impl Write for Input {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn fr10_nfr1_freezing_thawing_and_letting_go_are_orders_the_kernel_reads() {
        let (orders, input) = (KernelOrders::default(), Input::default());
        assert!(orders.freeze().is_err(), "no kernel runs");
        orders.begin(input.clone());
        orders.freeze().unwrap();
        orders.clone().thaw().unwrap();
        orders.let_go_before_resting().unwrap();
        orders.let_go().unwrap();
        orders.work(Speed::Frugal).unwrap();
        orders.opens("com.example.app").unwrap();
        orders.opens_one().unwrap();
        assert!(
            orders.opens("app\nend").is_err(),
            "that would be two orders"
        );
        let written = String::from_utf8(input.0.lock().unwrap().clone()).unwrap();
        let read: Vec<_> = written.lines().map(Order::parse).collect();
        assert_eq!(
            read,
            [
                Some(Order::Rest),
                Some(Order::GoOn),
                Some(Order::LetGo(Quiet::Soon)),
                Some(Order::LetGo(Quiet::Rests)),
                Some(Order::Work(Speed::Frugal)),
                Some(Order::Opens(Some("com.example.app".to_owned()))),
                Some(Order::Opens(None))
            ]
        );
        assert!(orders.end());
        assert!(!orders.end());
        assert!(orders.thaw().is_err());
        // The kernel saw the end of its input: nothing holds it any longer.
        assert_eq!(Arc::strong_count(&input.0), 1);
    }

    /// A kernel that was asked to power off can still be told to write and end, as its input is
    /// there until it has ended.
    #[test]
    fn fr2_powering_off_and_ending_are_two_orders() {
        let (orders, input) = (KernelOrders::default(), Input::default());
        assert!(orders.power_off().is_err(), "no kernel runs");
        assert!(orders.write_and_end().is_err(), "no kernel runs");
        orders.begin(input.clone());
        orders.power_off().unwrap();
        orders.write_and_end().unwrap();
        let written = String::from_utf8(input.0.lock().unwrap().clone()).unwrap();
        let read: Vec<_> = written.lines().map(Order::parse).collect();
        assert_eq!(read, [Some(Order::PowerOff), Some(Order::End)]);
        assert!(orders.end(), "the input was still there");
    }

    #[test]
    fn fr10_the_kernels_program_reads_the_orders_the_service_writes() {
        for order in [
            Order::Rest,
            Order::GoOn,
            Order::LetGo(Quiet::Soon),
            Order::LetGo(Quiet::Rests),
            Order::Work(Speed::Full),
            Order::Work(Speed::Usual),
            Order::Work(Speed::Frugal),
            Order::Opens(None),
            Order::Opens(Some("com.example.app".to_owned())),
            Order::PowerOff,
            Order::End,
        ] {
            assert!(order.line().ends_with('\n'));
            assert_eq!(Order::parse(&order.line()), Some(order));
        }
        assert_eq!(Order::parse("work hard"), None);
        assert_eq!(Order::parse("opens "), None);
        assert_eq!(Order::parse(""), None);
    }
}
