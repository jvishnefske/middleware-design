//! USB device setup: a single CDC-NCM Ethernet function.
//!
//! The device enumerates as VID:PID [`USB_VID`]:[`USB_PID`]
//! (0xc0de:0xcafe) with manufacturer "middleware". The host sees a USB
//! Ethernet adapter (Linux `cdc_ncm`) whose far end is this firmware's
//! embassy-net stack.
//!
//! [`build`] allocates the descriptor buffers and NCM state in
//! `StaticCell`s and returns the three pieces the tasks need: the
//! [`UsbDevice`] (run by [`usb_task`]), the NCM runner that moves frames
//! between USB and the network driver channel (run by [`ncm_task`]), and the
//! embassy-net device handed to [`crate::net::create_stack`].

use embassy_rp::peripherals::USB;
use embassy_rp::usb::Driver;
use embassy_usb::class::cdc_ncm::embassy_net::{Device, Runner, State as NetState};
use embassy_usb::class::cdc_ncm::{CdcNcmClass, State};
use embassy_usb::{Builder, Config, UsbDevice};
use static_cell::StaticCell;

/// USB vendor ID.
pub const USB_VID: u16 = 0xc0de;

/// USB product ID.
pub const USB_PID: u16 = 0xcafe;

/// Ethernet MTU carried over NCM.
pub const NCM_MTU: usize = 1514;

/// Number of receive / transmit frame buffers in the NCM-to-net channel.
const NCM_QUEUE: usize = 4;

/// MAC address of the device side of the link (locally administered).
const DEVICE_MAC: [u8; 6] = [0x02, 0x6d, 0x77, 0x00, 0x00, 0x01];

/// MAC address reported to the host for its side of the link.
const HOST_MAC: [u8; 6] = [0x02, 0x6d, 0x77, 0x00, 0x00, 0x02];

/// Max packet size of the NCM bulk endpoints (full-speed maximum).
const NCM_MAX_PACKET: u16 = 64;

/// Concrete RP2040 USB driver type.
pub type UsbDriver = Driver<'static, USB>;

/// embassy-net device backed by NCM.
pub type NcmDevice = Device<'static, NCM_MTU>;

/// Runner that shuttles Ethernet frames between USB and [`NcmDevice`].
pub type NcmRunner = Runner<'static, UsbDriver, NCM_MTU>;

/// Device descriptor configuration: IAD composite so the host binds
/// `cdc_ncm` to the NCM function.
fn device_config() -> Config<'static> {
    let mut config = Config::new(USB_VID, USB_PID);
    config.manufacturer = Some("middleware");
    config.product = Some("middleware RP2040 link");
    config.serial_number = Some("0001");
    config.max_power = 100;
    config.max_packet_size_0 = 64;
    config.composite_with_iads = true;
    config.device_class = 0xEF;
    config.device_sub_class = 0x02;
    config.device_protocol = 0x01;
    config
}

/// Builds the USB device with its CDC-NCM function.
///
/// Must be called once (the `StaticCell`s panic on a second `init`, an
/// unrecoverable startup error).
pub fn build(driver: UsbDriver) -> (UsbDevice<'static, UsbDriver>, NcmRunner, NcmDevice) {
    static CONFIG_DESCRIPTOR: StaticCell<[u8; 256]> = StaticCell::new();
    static BOS_DESCRIPTOR: StaticCell<[u8; 256]> = StaticCell::new();
    static MSOS_DESCRIPTOR: StaticCell<[u8; 256]> = StaticCell::new();
    static CONTROL_BUF: StaticCell<[u8; 128]> = StaticCell::new();
    static NCM_STATE: StaticCell<State<'static>> = StaticCell::new();
    static NET_STATE: StaticCell<NetState<NCM_MTU, NCM_QUEUE, NCM_QUEUE>> = StaticCell::new();

    let mut builder = Builder::new(
        driver,
        device_config(),
        CONFIG_DESCRIPTOR.init([0; 256]),
        BOS_DESCRIPTOR.init([0; 256]),
        MSOS_DESCRIPTOR.init([0; 256]),
        CONTROL_BUF.init([0; 128]),
    );
    let ncm = CdcNcmClass::new(
        &mut builder,
        NCM_STATE.init(State::new()),
        HOST_MAC,
        NCM_MAX_PACKET,
    );
    let (runner, device) = ncm.into_embassy_net_device(NET_STATE.init(NetState::new()), DEVICE_MAC);
    (builder.build(), runner, device)
}

/// Runs the USB device state machine (enumeration, control transfers).
#[embassy_executor::task]
pub async fn usb_task(mut device: UsbDevice<'static, UsbDriver>) -> ! {
    device.run().await
}

/// Runs the CDC-NCM frame pump.
#[embassy_executor::task]
pub async fn ncm_task(runner: NcmRunner) -> ! {
    runner.run().await
}
