//! WebSocket I/O: opens the link and maps its events to reducer messages.
//!
//! [`Link`] owns one `ewebsock` connection. Each binary WebSocket message is
//! one link frame and becomes [`Msg::BinaryReceived`]; `Opened` becomes
//! [`Msg::Connected`]; an error or close becomes [`Msg::Disconnected`].
//! Text and other message kinds are not part of the link protocol and are
//! dropped. Dropping a `Link` closes the socket, and events of a dropped
//! link are never delivered, so a stale session cannot reach the reducer.

use ewebsock::{WsEvent, WsMessage, WsReceiver, WsSender};
use web_core::Msg;

/// Events drained per frame; bounds the work of one UI frame.
const MAX_EVENTS_PER_POLL: usize = 1024;

/// One open WebSocket.
pub struct Link {
    sender: WsSender,
    receiver: WsReceiver,
}

impl Link {
    /// Starts connecting to `url`; `wake` is called on every incoming event
    /// so the UI repaints.
    ///
    /// # Errors
    /// Returns `ewebsock`'s message if the socket cannot be created.
    pub fn open(url: &str, wake: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
        let (sender, receiver) =
            ewebsock::connect_with_wakeup(url, ewebsock::Options::default(), wake)?;
        Ok(Self { sender, receiver })
    }

    /// Sends one binary message.
    pub fn send(&mut self, bytes: Vec<u8>) {
        self.sender.send(WsMessage::Binary(bytes));
    }

    /// Closes the socket.
    pub fn close(mut self) {
        self.sender.close();
    }

    /// Drains up to [`MAX_EVENTS_PER_POLL`] pending events as messages.
    pub fn poll(&self) -> Vec<Msg> {
        std::iter::from_fn(|| self.receiver.try_recv())
            .take(MAX_EVENTS_PER_POLL)
            .filter_map(to_msg)
            .collect()
    }
}

/// Maps one WebSocket event to a reducer message.
fn to_msg(event: WsEvent) -> Option<Msg> {
    match event {
        WsEvent::Opened => Some(Msg::Connected),
        WsEvent::Message(WsMessage::Binary(bytes)) => Some(Msg::BinaryReceived(bytes)),
        WsEvent::Message(_) => None,
        WsEvent::Error(reason) => Some(Msg::Disconnected { reason }),
        WsEvent::Closed => Some(Msg::Disconnected {
            reason: "connection closed".to_string(),
        }),
    }
}
