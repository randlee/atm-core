#[cfg(any(test, feature = "test-utils"))]
use std::marker::PhantomData;

pub use atm_storage::derive_ack_requirement;

use crate::schema::InboxMessage;
use crate::types::{AckRequirementState, AckState, DisplayBucket, MessageClass, ReadState};
#[cfg(any(test, feature = "test-utils"))]
use crate::types::{NoAckState, PendingAckState, ReadReadState, UnreadReadState};

#[cfg(any(test, feature = "test-utils"))]
#[derive(Debug, Clone)]
pub struct StoredMessage<R, A> {
    pub envelope: InboxMessage,
    _read: PhantomData<R>, // covariant in R; the typestate marker is never mutably borrowed.
    _ack: PhantomData<A>,  // covariant in A; the typestate marker is never mutably borrowed.
}

#[cfg(any(test, feature = "test-utils"))]
impl StoredMessage<UnreadReadState, NoAckState> {
    pub(crate) fn unread_no_ack(envelope: InboxMessage) -> Self {
        Self {
            envelope,
            _read: PhantomData,
            _ack: PhantomData,
        }
    }

    pub fn display_without_ack(self) -> StoredMessage<ReadReadState, NoAckState> {
        self.mark_read()
    }

    pub fn mark_read(mut self) -> StoredMessage<ReadReadState, NoAckState> {
        self.envelope.read = true;
        StoredMessage::read_no_ack(self.envelope)
    }
}

#[cfg(any(test, feature = "test-utils"))]
impl StoredMessage<UnreadReadState, PendingAckState> {
    pub(crate) fn unread_pending_ack(envelope: InboxMessage) -> Self {
        Self {
            envelope,
            _read: PhantomData,
            _ack: PhantomData,
        }
    }

    pub fn mark_read_pending_ack(mut self) -> StoredMessage<ReadReadState, PendingAckState> {
        self.envelope.read = true;
        StoredMessage::read_pending_ack(self.envelope)
    }
}

#[cfg(any(test, feature = "test-utils"))]
impl StoredMessage<ReadReadState, NoAckState> {
    pub(crate) fn read_no_ack(envelope: InboxMessage) -> Self {
        Self {
            envelope,
            _read: PhantomData,
            _ack: PhantomData,
        }
    }
}

#[cfg(any(test, feature = "test-utils"))]
impl StoredMessage<ReadReadState, PendingAckState> {
    pub(crate) fn read_pending_ack(envelope: InboxMessage) -> Self {
        Self {
            envelope,
            _read: PhantomData,
            _ack: PhantomData,
        }
    }
}

#[cfg(any(test, feature = "test-utils"))]
#[derive(Debug, Clone)]
pub enum TransitionedMessage {
    ReadNoAck(StoredMessage<ReadReadState, NoAckState>),
    ReadPendingAck(StoredMessage<ReadReadState, PendingAckState>),
    Unchanged(InboxMessage),
}

#[cfg(any(test, feature = "test-utils"))]
impl TransitionedMessage {
    pub fn into_envelope(self) -> InboxMessage {
        match self {
            Self::ReadNoAck(message) => message.envelope,
            Self::ReadPendingAck(message) => message.envelope,
            Self::Unchanged(envelope) => envelope,
        }
    }
}

pub fn derive_read_state(message: &InboxMessage) -> ReadState {
    if message.read {
        ReadState::Read
    } else {
        ReadState::Unread
    }
}

pub fn derive_ack_state(message: &InboxMessage) -> AckState {
    match derive_ack_requirement(message) {
        AckRequirementState::NotRequired => AckState::NoAckRequired,
        AckRequirementState::RequiredPending => AckState::PendingAck,
        AckRequirementState::RequiredAcknowledged => AckState::Acknowledged,
    }
}

pub fn classify_message(message: &InboxMessage) -> MessageClass {
    let read_state = derive_read_state(message);
    let ack_state = derive_ack_state(message);

    debug_assert!(
        !matches!(
            (read_state, ack_state),
            (ReadState::Unread, AckState::Acknowledged)
        ),
        "inconsistent message state: unread message cannot already be acknowledged"
    );

    match (read_state, ack_state) {
        (ReadState::Unread, AckState::NoAckRequired) => MessageClass::Unread,
        (ReadState::Unread, AckState::PendingAck) => MessageClass::PendingAck,
        (ReadState::Unread, AckState::Acknowledged) => MessageClass::Acknowledged,
        (ReadState::Read, AckState::NoAckRequired) => MessageClass::Read,
        (ReadState::Read, AckState::PendingAck) => MessageClass::PendingAck,
        (ReadState::Read, AckState::Acknowledged) => MessageClass::Acknowledged,
    }
}

pub fn display_bucket_for_class(class: MessageClass) -> DisplayBucket {
    match class {
        MessageClass::Unread => DisplayBucket::Unread,
        MessageClass::PendingAck => DisplayBucket::PendingAck,
        MessageClass::Acknowledged | MessageClass::Read => DisplayBucket::History,
    }
}
