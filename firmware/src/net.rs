//! embassy-net IPv4 stack on the CDC-NCM interface.
//!
//! The device has the static address [`DEVICE_IPV4`]/[`IPV4_PREFIX`]
//! (169.254.1.61/16) with no gateway and no DNS. The host gets
//! [`HOST_IPV4`] (169.254.1.62) from the responder in [`crate::dhcp`].
//! IPv6 is not enabled.
//!
//! [`create_stack`] builds the stack with statically allocated resources
//! ([`SOCKET_COUNT`] socket slots); [`net_task`] runs its event loop.

use embassy_net::{Ipv4Address, Ipv4Cidr, Runner, Stack, StackResources, StaticConfigV4};
use static_cell::StaticCell;

use crate::usb::{NcmDevice, NCM_MTU};

/// Device address on the NCM link.
pub const DEVICE_IPV4: [u8; 4] = [169, 254, 1, 61];

/// Address the DHCP responder leases to the host.
pub const HOST_IPV4: [u8; 4] = [169, 254, 1, 62];

/// Prefix length of the link-local network.
pub const IPV4_PREFIX: u8 = 16;

/// Socket slots: one UDP (DHCP), one TCP (WebSocket), one spare.
pub const SOCKET_COUNT: usize = 3;

/// Seed for smoltcp's TCP initial sequence numbers and ephemeral ports.
///
/// Fixed rather than drawn from the ROSC: the link is a point-to-point USB
/// cable to one host, so ISN predictability is not a meaningful threat
/// here. Replace with `embassy_rp::clocks::RoscRng` if that changes.
const RANDOM_SEED: u64 = 0x6d69_6464_6c65_7761;

/// Concrete embassy-net runner type for the NCM device.
pub type NetRunner = Runner<'static, NcmDevice>;

/// Builds the network stack with the static link-local address.
///
/// Must be called once; a second call panics in `StaticCell::init`, which
/// is an unrecoverable startup error.
pub fn create_stack(device: NcmDevice) -> (Stack<'static>, NetRunner) {
    let [a, b, c, d] = DEVICE_IPV4;
    let config = embassy_net::Config::ipv4_static(StaticConfigV4 {
        address: Ipv4Cidr::new(Ipv4Address::new(a, b, c, d), IPV4_PREFIX),
        gateway: None,
        dns_servers: heapless::Vec::new(),
    });
    static RESOURCES: StaticCell<StackResources<SOCKET_COUNT>> = StaticCell::new();
    let resources = RESOURCES.init(StackResources::new());
    embassy_net::new(device, config, resources, RANDOM_SEED)
}

/// Runs the embassy-net stack (smoltcp polling, timers, socket wakeups).
#[embassy_executor::task]
pub async fn net_task(mut runner: NetRunner) -> ! {
    defmt::debug!("net: stack running, MTU {}", NCM_MTU);
    runner.run().await
}
