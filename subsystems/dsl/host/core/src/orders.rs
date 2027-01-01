//! What the service tells a guest's kernel while it runs, over the input of the kernel's
//! program: each line is an order of the core's, and the end of the input is the guest's power
//! button.

use std::io::Write;
use std::sync::{Mutex, MutexGuard, PoisonError};

use dsx_process::orders::KernelOrders;

/// The way to one kernel, before, while and after it runs.
#[derive(Default)]
pub struct Kernel {
    orders: KernelOrders,
    is_pressed: Mutex<bool>,
}

impl Kernel {
    fn is_pressed_now(&self) -> MutexGuard<'_, bool> {
        self.is_pressed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The kernel's program runs and reads `input`.
    pub fn runs(&self, input: impl Write + Send + 'static) {
        let is_pressed = self.is_pressed_now();
        // Pressed before there was a guest: it is shut down as it starts.
        if !*is_pressed {
            self.orders.begin(input);
        }
    }

    /// Presses the power button, once for all.
    pub fn press(&self) {
        *self.is_pressed_now() = true;
        self.orders.end();
    }

    pub fn is_pressed(&self) -> bool {
        *self.is_pressed_now()
    }

    /// Has the guest let go of what nothing uses. One that does not run, or shuts down, has
    /// nothing to be asked for.
    pub fn let_go(&self) {
        let _ = self.orders.let_go();
    }

    /// The user opened an app, so the guest starts a program next. One that does not run yet starts
    /// many before it.
    pub fn app_opens(&self) {
        let _ = self.orders.opens_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_process::orders::{Order, Quiet};
    use std::io;
    use std::sync::Arc;

    #[derive(Clone, Default)]
    struct Input(Arc<Mutex<Vec<u8>>>);

    impl Write for Input {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Input {
        fn orders(&self) -> Vec<Option<Order>> {
            let said = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
            said.lines().map(Order::parse).collect()
        }

        fn is_open(&self) -> bool {
            Arc::strong_count(&self.0) > 1
        }
    }

    #[test]
    fn l_nfr1_only_a_guest_that_runs_is_asked_to_let_go() {
        let (kernel, input) = (Kernel::default(), Input::default());
        kernel.let_go();
        kernel.runs(input.clone());
        assert_eq!(input.orders(), []);
        kernel.let_go();
        assert_eq!(input.orders(), [Some(Order::LetGo(Quiet::Rests))]);
        kernel.press();
        kernel.let_go();
        assert_eq!(input.orders(), [Some(Order::LetGo(Quiet::Rests))]);
    }

    #[test]
    fn x_fr23_an_app_that_the_user_opens_is_told_to_a_kernel_that_runs() {
        let (kernel, input) = (Kernel::default(), Input::default());
        kernel.app_opens();
        kernel.runs(input.clone());
        assert_eq!(input.orders(), []);
        kernel.app_opens();
        assert_eq!(input.orders(), [Some(Order::Opens(None))]);
        kernel.press();
        kernel.app_opens();
        assert_eq!(input.orders().len(), 1);
    }

    #[test]
    fn l_fr13_the_end_of_the_input_is_the_power_button() {
        let (kernel, input) = (Kernel::default(), Input::default());
        kernel.runs(input.clone());
        assert!(input.is_open() && !kernel.is_pressed());
        kernel.press();
        assert!(!input.is_open() && kernel.is_pressed());

        // Pressed before the guest starts, it is over at once.
        let (kernel, input) = (Kernel::default(), Input::default());
        kernel.press();
        kernel.runs(input.clone());
        assert!(!input.is_open() && kernel.is_pressed());
    }
}
