use crate::channel::ChannelKind;
use crate::channel::receive::ChannelReceiveError;
use crate::channel::registry::ChannelId;
use crate::packet::error::PacketError;
use bytes::Bytes;
use crossbeam_channel::TrySendError;

pub type Result<T> = core::result::Result<T, TransportError>;
#[derive(thiserror::Error, Debug)]
pub enum TransportError {
    #[error(transparent)]
    SerializationError(#[from] lightyear_serde::SerializationError),
    #[error(transparent)]
    PacketError(#[from] PacketError),
    #[error("channel {0:?} was not found")]
    ChannelNotFound(ChannelKind),
    #[error("channel {0:?} was not found")]
    ChannelIdNotFound(ChannelId),
    #[error("receiver channel error: {0}")]
    ChannelReceiveError(#[from] ChannelReceiveError),
    #[error("error sending data: {0}")]
    ChannelSendError(#[from] TrySendError<(ChannelKind, Bytes, f32)>),
}

impl TransportError {
    /// OpenHL: true for a received message that a channel refused (a fragment count over the cap,
    /// a bad fragment index or size, too many half-received messages on a reliable channel...).
    /// A conforming peer never sends one, and the packet was already acknowledged at the packet
    /// level, so on a reliable channel dropping it would silently lose the message for good: the
    /// transport disconnects the peer instead (plugin.rs).
    pub fn disconnects_peer(&self) -> bool {
        matches!(
            self,
            Self::ChannelReceiveError(_) | Self::PacketError(PacketError::ChannelReceiveError(_))
        )
    }
}
