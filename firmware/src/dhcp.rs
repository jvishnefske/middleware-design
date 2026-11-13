//! Minimal DHCPv4 responder for the point-to-point USB CDC-NCM link.
//!
//! The host side of the NCM link is the only DHCP client this device ever
//! sees, so the responder hands out exactly one fixed lease
//! ([`DhcpConfig::LINK_LOCAL`]: client 169.254.1.62/16, server
//! 169.254.1.61, 3600 s) and recognises only two client messages:
//! DHCPDISCOVER (answered with DHCPOFFER) and DHCPREQUEST (answered with
//! DHCPACK). Every other packet is ignored. No router or DNS option is sent,
//! so the host never installs a default route through the device.
//!
//! # Structure
//!
//! Functional core, imperative shell:
//!
//! - [`parse_request`] and [`build_response`] are pure functions over byte
//!   slices with no I/O and no panics (all indexing goes through `get`), so
//!   they can be moved into a host-testable library crate unchanged.
//! - [`dhcp_task`] is the thin async shell: it owns one UDP socket on port
//!   67, feeds received datagrams to the core and broadcasts the reply to
//!   255.255.255.255:68.
//!
//! Derived from `hil-backplane/src/dhcp.rs` in the i2c-hil archive, rewritten
//! to satisfy the `indexing_slicing` and `as_conversions` lints.

use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{IpAddress, IpEndpoint, Stack};

/// Size of the fixed response buffer; a reply is 240 bytes of BOOTP header
/// plus 22 bytes of options, rounded up.
pub const DHCP_RESPONSE_MAX: usize = 300;

/// Size of the UDP receive buffer (the minimum datagram every DHCP client
/// must accept, RFC 2131 section 2).
const DHCP_RX_MAX: usize = 576;

/// Offset of the magic cookie; DHCP options start right after it.
const COOKIE_OFFSET: usize = 236;

/// First byte of the options field.
const OPTIONS_OFFSET: usize = 240;

/// RFC 2131 magic cookie that marks a BOOTP packet as DHCP.
const DHCP_MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];

/// UDP port the server listens on.
const SERVER_PORT: u16 = 67;

/// UDP port replies are sent to.
const CLIENT_PORT: u16 = 68;

/// DHCP option codes used by this responder.
mod opt {
    /// Padding byte (no length field).
    pub const PAD: u8 = 0;
    /// Subnet mask.
    pub const SUBNET_MASK: u8 = 1;
    /// IP address lease time.
    pub const LEASE_TIME: u8 = 51;
    /// DHCP message type.
    pub const MESSAGE_TYPE: u8 = 53;
    /// Server identifier.
    pub const SERVER_ID: u8 = 54;
    /// End of options (no length field).
    pub const END: u8 = 255;
}

/// The client message types this responder answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, defmt::Format)]
pub enum DhcpMessageType {
    /// DHCPDISCOVER (option 53 value 1), answered with DHCPOFFER.
    Discover,
    /// DHCPREQUEST (option 53 value 3), answered with DHCPACK.
    Request,
}

impl DhcpMessageType {
    /// Maps the option-53 value of a client message, if it is one we answer.
    const fn from_client_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Discover),
            3 => Some(Self::Request),
            _ => None,
        }
    }

    /// Option-53 value of the reply: OFFER (2) for Discover, ACK (5) for
    /// Request.
    const fn reply_code(self) -> u8 {
        match self {
            Self::Discover => 2,
            Self::Request => 5,
        }
    }
}

/// Fields copied from a valid client request into the reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedRequest {
    /// Transaction ID chosen by the client.
    pub xid: [u8; 4],
    /// BOOTP flags (bit 15 is the broadcast flag).
    pub flags: [u8; 2],
    /// Client hardware address field, 16 bytes including padding.
    pub chaddr: [u8; 16],
    /// Which message the client sent.
    pub message_type: DhcpMessageType,
}

/// Lease parameters handed to the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DhcpConfig {
    /// This device's address; sent as `siaddr` and option 54.
    pub server_ip: [u8; 4],
    /// The address offered to the host (`yiaddr`).
    pub client_ip: [u8; 4],
    /// Subnet mask (option 1).
    pub subnet_mask: [u8; 4],
    /// Lease time in seconds (option 51).
    pub lease_time_secs: u32,
}

impl DhcpConfig {
    /// The link-local lease used on the NCM link: device 169.254.1.61,
    /// host 169.254.1.62, /16, one hour.
    pub const LINK_LOCAL: Self = Self {
        server_ip: crate::net::DEVICE_IPV4,
        client_ip: crate::net::HOST_IPV4,
        subnet_mask: [255, 255, 0, 0],
        lease_time_secs: 3600,
    };
}

/// Why [`build_response`] could not produce a reply. Unreachable with the
/// fixed-size buffer, but reported instead of panicking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, defmt::Format)]
pub enum BuildError {
    /// A field would have been written past the end of the buffer.
    BufferTooSmall,
}

/// Copies `N` bytes starting at `at` out of `data`, or `None` if short.
fn read_array<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    let end = at.checked_add(N)?;
    data.get(at..end)?.try_into().ok()
}

/// Finds the DHCP message type (option 53) in an options field.
///
/// Walks the TLV list once; every iteration advances the cursor by at least
/// one byte, so the loop is bounded by `options.len()`.
fn find_message_type(options: &[u8]) -> Option<DhcpMessageType> {
    let mut pos = 0usize;
    while let Some(&code) = options.get(pos) {
        match code {
            opt::PAD => pos = pos.checked_add(1)?,
            opt::END => return None,
            _ => {
                let len = usize::from(*options.get(pos.checked_add(1)?)?);
                if code == opt::MESSAGE_TYPE && len == 1 {
                    let value = *options.get(pos.checked_add(2)?)?;
                    return DhcpMessageType::from_client_code(value);
                }
                pos = pos.checked_add(2)?.checked_add(len)?;
            }
        }
    }
    None
}

/// Parses a DHCP client message from a UDP payload.
///
/// Returns `None` if the payload is shorter than the 240-byte BOOTP header,
/// is not a BOOTREQUEST (op 1), lacks the magic cookie, or carries no
/// message type we answer (Discover or Request).
pub fn parse_request(data: &[u8]) -> Option<ParsedRequest> {
    if data.first() != Some(&1) {
        return None;
    }
    if read_array::<4>(data, COOKIE_OFFSET)? != DHCP_MAGIC_COOKIE {
        return None;
    }
    let message_type = find_message_type(data.get(OPTIONS_OFFSET..)?)?;
    Some(ParsedRequest {
        xid: read_array(data, 4)?,
        flags: read_array(data, 10)?,
        chaddr: read_array(data, 28)?,
        message_type,
    })
}

/// Writes `bytes` into `buf` at `at` and returns the offset just past them.
fn put(buf: &mut [u8], at: usize, bytes: &[u8]) -> Result<usize, BuildError> {
    let end = at
        .checked_add(bytes.len())
        .ok_or(BuildError::BufferTooSmall)?;
    buf.get_mut(at..end)
        .ok_or(BuildError::BufferTooSmall)?
        .copy_from_slice(bytes);
    Ok(end)
}

/// Builds the OFFER or ACK answering `request` into `buf`.
///
/// The buffer is zeroed first; returns the number of bytes of the reply.
pub fn build_response(
    request: &ParsedRequest,
    config: &DhcpConfig,
    buf: &mut [u8; DHCP_RESPONSE_MAX],
) -> Result<usize, BuildError> {
    *buf = [0u8; DHCP_RESPONSE_MAX];
    // op = BOOTREPLY, htype = Ethernet, hlen = 6.
    put(buf, 0, &[2, 1, 6])?;
    put(buf, 4, &request.xid)?;
    put(buf, 10, &request.flags)?;
    put(buf, 16, &config.client_ip)?;
    put(buf, 20, &config.server_ip)?;
    put(buf, 28, &request.chaddr)?;
    let mut pos = put(buf, COOKIE_OFFSET, &DHCP_MAGIC_COOKIE)?;
    pos = put(
        buf,
        pos,
        &[opt::MESSAGE_TYPE, 1, request.message_type.reply_code()],
    )?;
    pos = put(buf, pos, &[opt::SUBNET_MASK, 4])?;
    pos = put(buf, pos, &config.subnet_mask)?;
    pos = put(buf, pos, &[opt::LEASE_TIME, 4])?;
    pos = put(buf, pos, &config.lease_time_secs.to_be_bytes())?;
    pos = put(buf, pos, &[opt::SERVER_ID, 4])?;
    pos = put(buf, pos, &config.server_ip)?;
    put(buf, pos, &[opt::END])
}

/// Async shell: answers DHCP on UDP port 67 forever.
///
/// Socket buffers live in the task's future (statically allocated in the
/// executor arena). Receive or send errors are logged and the loop moves on
/// to the next datagram; a bind failure is logged and the task parks, since
/// the rest of the firmware is still useful with a manually configured host.
#[embassy_executor::task]
pub async fn dhcp_task(stack: Stack<'static>) {
    let mut rx_meta = [PacketMetadata::EMPTY; 1];
    let mut tx_meta = [PacketMetadata::EMPTY; 1];
    let mut rx_buf = [0u8; DHCP_RX_MAX];
    let mut tx_buf = [0u8; DHCP_RX_MAX];
    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut rx_buf, &mut tx_meta, &mut tx_buf);
    if let Err(e) = socket.bind(SERVER_PORT) {
        defmt::error!("dhcp: bind port {} failed: {}", SERVER_PORT, e);
        return;
    }
    defmt::info!("dhcp: responder listening on port {}", SERVER_PORT);

    let config = DhcpConfig::LINK_LOCAL;
    let reply_to = IpEndpoint::new(IpAddress::v4(255, 255, 255, 255), CLIENT_PORT);
    let mut recv = [0u8; DHCP_RX_MAX];
    let mut reply = [0u8; DHCP_RESPONSE_MAX];
    loop {
        let len = match socket.recv_from(&mut recv).await {
            Ok((len, _from)) => len,
            Err(e) => {
                defmt::warn!("dhcp: recv error {}", e);
                continue;
            }
        };
        let Some(request) = recv.get(..len).and_then(parse_request) else {
            continue;
        };
        match build_response(&request, &config, &mut reply) {
            Ok(n) => {
                defmt::debug!("dhcp: answering {}", request.message_type);
                if let Some(out) = reply.get(..n) {
                    if let Err(e) = socket.send_to(out, reply_to).await {
                        defmt::warn!("dhcp: send error {}", e);
                    }
                }
            }
            Err(e) => defmt::warn!("dhcp: build failed {}", e),
        }
    }
}
