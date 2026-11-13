//! RP2040 transport shell for the middleware device core.
//!
//! The firmware enumerates as a USB CDC-NCM Ethernet adapter
//! (VID:PID 0xc0de:0xcafe, see [`usb`]), runs an embassy-net IPv4 stack at
//! 169.254.1.61/16 ([`net`]), leases 169.254.1.62 to the host with a
//! minimal DHCP responder ([`dhcp`]) and serves the WebSocket link on TCP
//! port 80 ([`link`]). A fixed-rate control loop ([`control`]) exchanges
//! messages with the link over bounded channels ([`ipc`]).
//!
//! # Task layout and priority separation
//!
//! | Core | Executor                  | Tasks                                                      |
//! |------|---------------------------|------------------------------------------------------------|
//! | 0    | thread (`main`)           | `usb_task`, `ncm_task`, `net_task`, `dhcp_task`, `ws_task` |
//! | 1    | thread (`CORE1_EXECUTOR`) | `control_task` (100 Hz `Ticker`)                           |
//!
//! Control must never be delayed by link traffic. The obvious embassy
//! approach, an `InterruptExecutor` on a software interrupt at higher
//! priority, is not used: its interrupt handler must call
//! `InterruptExecutor::on_interrupt`, which is an `unsafe fn`, and this
//! project forbids handwritten `unsafe`. Instead control runs on the
//! RP2040's second core with its own executor, started through the safe
//! `embassy_rp::multicore::spawn_core1`. Core 1 runs nothing else, so USB,
//! smoltcp and WebSocket work on core 0 cannot preempt or starve it. The
//! only shared resources are the three `ipc` channels, whose critical
//! sections copy one small message, and the embassy-time alarm (whose
//! interrupt is serviced on core 0 and wakes core 1 with `SEV`).
//!
//! # Lints
//!
//! The package carries the parent workspace's lint table unchanged,
//! including `unsafe_code = "forbid"`. The `unsafe` emitted by
//! `#[embassy_executor::main]`, `#[embassy_executor::task]` and
//! `bind_interrupts!` originates in external macro expansions and does not
//! trip the lint, so no relaxation is needed.
//!
//! # Panics
//!
//! The only panicking paths are startup ones: `defmt::unwrap!` on
//! `Spawner::spawn` (task pool exhausted) and `StaticCell::init` /
//! `ConstStaticCell::take` (called twice). Both are unrecoverable startup
//! errors. `panic-probe` reports any panic over RTT.

#![no_std]
#![no_main]

mod control;
mod dhcp;
mod ipc;
mod link;
mod net;
mod usb;

use defmt::unwrap;
use embassy_executor::{Executor, Spawner};
use embassy_rp::bind_interrupts;
use embassy_rp::multicore::{spawn_core1, Stack as CoreStack};
use embassy_rp::peripherals::USB;
use embassy_rp::usb::{Driver, InterruptHandler};
use static_cell::{ConstStaticCell, StaticCell};
use {defmt_rtt as _, panic_probe as _};

bind_interrupts!(struct Irqs {
    USBCTRL_IRQ => InterruptHandler<USB>;
});

/// Core 1 stack size in bytes; core 1 only runs the executor and the
/// control task's synchronous step.
const CORE1_STACK_SIZE: usize = 4096;

/// Core 1 stack, const-initialised so it is placed in `.bss` without a
/// stack copy.
static CORE1_STACK: ConstStaticCell<CoreStack<CORE1_STACK_SIZE>> =
    ConstStaticCell::new(CoreStack::new());

/// Executor that runs `control_task` alone on core 1.
static CORE1_EXECUTOR: StaticCell<Executor> = StaticCell::new();

/// Core 0 entry: start control on core 1, then the USB/network/link tasks.
#[embassy_executor::main]
async fn main(spawner: Spawner) {
    defmt::info!("middleware firmware starting");
    let p = embassy_rp::init(Default::default());

    spawn_core1(p.CORE1, CORE1_STACK.take(), move || {
        let executor = CORE1_EXECUTOR.init(Executor::new());
        executor.run(|spawner| unwrap!(spawner.spawn(control::control_task())))
    });

    let (usb_device, ncm_runner, net_device) = usb::build(Driver::new(p.USB, Irqs));
    unwrap!(spawner.spawn(usb::usb_task(usb_device)));
    unwrap!(spawner.spawn(usb::ncm_task(ncm_runner)));

    let (stack, net_runner) = net::create_stack(net_device);
    unwrap!(spawner.spawn(net::net_task(net_runner)));
    unwrap!(spawner.spawn(dhcp::dhcp_task(stack)));
    unwrap!(spawner.spawn(link::ws_task(stack)));

    defmt::info!(
        "middleware firmware ready: usb {=u16:x}:{=u16:x}, ws port {}, control {} Hz",
        usb::USB_VID,
        usb::USB_PID,
        link::WS_PORT,
        control::CONTROL_HZ
    );
}
