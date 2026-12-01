//! Fragment validation, reassembly, and decompression for channel receives.

// OpenHL: `vec` left this import (nothing is pre-allocated from the declared count any more) and
// `BTreeMap` joined it (fragments are stored as they arrive).
use alloc::{collections::BTreeMap, vec::Vec};
use bevy_platform::collections::HashMap;

use crate::channel::receive::ChannelReceiveError;

type Result<T> = core::result::Result<T, ChannelReceiveError>;
#[cfg(feature = "compression_lz4")]
use crate::packet::compression::CompressionAlgorithm;
use crate::packet::compression::{CompressionConfig, decompress_payload};
use crate::packet::error::PacketError;
use crate::packet::message::{FragmentCompression, FragmentData, MessageId};
use crate::packet::packet::FRAGMENT_SIZE;
use bytes::Bytes;
use core::time::Duration;
use lightyear_core::tick::Tick;
use tracing::trace;

// OpenHL: hard caps for fragment reassembly. The fragment count, index and message id of every
// fragment come from the remote peer. Before this patch one fragment declaring a huge count made the
// receiver allocate `count * fragment_size` bytes up front (allocation failure = process abort), and
// reliable channels never drop half-received messages, so smaller counts piled up per message id
// without limit.
//
// Sizing: OpenHL's largest legitimate traffic is the join burst. The whole server -> client stream in
// the first ~1.5 s after a join measures about 1.6 MB in total (client `net stats`, castle test runs),
// so no single message is larger. 16 MiB is ten times that, and matches the per-message cap upstream
// lightyear added after 0.31.0. Client -> server messages are far smaller.
/// Largest message, in bytes, that may be reassembled from fragments: at most
/// `MAX_FRAGMENTED_MESSAGE_SIZE / fragment_size` fragments (14 7xx at the default 1200-byte MTU).
pub(crate) const MAX_FRAGMENTED_MESSAGE_SIZE: usize = 16 * 1024 * 1024;
/// Most fragmented messages one channel may hold half-received at the same time.
pub(crate) const MAX_INCOMPLETE_FRAGMENTED_MESSAGES: usize = 256;
/// Most fragment payload bytes one channel may hold for half-received messages. One message of the
/// maximum size always fits.
pub(crate) const MAX_INCOMPLETE_FRAGMENT_BYTES: usize = MAX_FRAGMENTED_MESSAGE_SIZE;

/// `FragmentReceiver` is used to reconstruct fragmented messages
#[derive(Debug)]
pub struct FragmentReceiver {
    fragment_messages: HashMap<MessageId, FragmentConstructor>,
    fragment_size: usize,
    // OpenHL: payload bytes currently held by `fragment_messages`.
    buffered_bytes: usize,
    // OpenHL: what happens when a cap is reached. `true` on channels where a half-received message
    // may be lost (unreliable and sequenced): the oldest incomplete message is evicted. `false` on
    // ordered / unordered reliable channels: evicting would lose fragments the sender already saw
    // acknowledged and stall the channel for good, so the fragment is refused with an error and the
    // transport disconnects the peer instead.
    evict_oldest: bool,
    // OpenHL: insertion counter. The incomplete message with the smallest `seq` is the oldest.
    next_seq: u64,
}

impl FragmentReceiver {
    pub fn new() -> Self {
        Self {
            fragment_messages: HashMap::default(),
            fragment_size: FRAGMENT_SIZE,
            buffered_bytes: 0,
            evict_oldest: false,
            next_seq: 0,
        }
    }

    pub(crate) fn set_fragment_size(&mut self, fragment_size: usize) {
        debug_assert!(fragment_size > 0);
        self.fragment_size = fragment_size;
    }

    /// OpenHL: whether a full receiver evicts its oldest incomplete message (`true`) or refuses the
    /// new fragment with an error (`false`, the default).
    pub(crate) fn set_evict_oldest(&mut self, evict_oldest: bool) {
        self.evict_oldest = evict_oldest;
    }

    /// OpenHL: largest fragment count accepted at the current fragment size.
    fn max_fragments(&self) -> usize {
        (MAX_FRAGMENTED_MESSAGE_SIZE / self.fragment_size.max(1)).max(1)
    }

    /// OpenHL: drops the oldest incomplete message other than `keep`; false if there is none.
    fn evict_oldest_except(&mut self, keep: Option<MessageId>) -> bool {
        let oldest = self
            .fragment_messages
            .iter()
            .filter(|(id, _)| Some(**id) != keep)
            .min_by_key(|(_, c)| c.seq)
            .map(|(id, _)| *id);
        let Some(id) = oldest else {
            return false;
        };
        if let Some(c) = self.fragment_messages.remove(&id) {
            self.buffered_bytes -= c.buffered_bytes;
        }
        true
    }

    /// Discard all messages for which the latest fragment was received before the cleanup time
    /// (i.e. we probably lost some fragments and we will never complete the message)
    ///
    /// If we don't keep track of the last received time, we will never clean up the messages.
    pub fn cleanup(&mut self, cleanup_time: Duration) {
        // OpenHL: also releases the dropped messages' bytes from `buffered_bytes`.
        let mut freed = 0;
        self.fragment_messages.retain(|_, c| {
            let keep = c
                .last_received
                .map(|t| t > cleanup_time)
                .unwrap_or_else(|| true);
            if !keep {
                freed += c.buffered_bytes;
            }
            keep
        });
        self.buffered_bytes -= freed;
    }

    /// Receive a fragment of a FragmentData message.
    ///
    /// When we complete the final message by aggregating all fragments, we will return the
    /// `remote_sent_tick` associated with the first fragment received.
    pub fn receive_fragment(
        &mut self,
        fragment: FragmentData,
        remote_sent_tick: Tick,
        current_time: Option<Duration>,
        compression: CompressionConfig,
    ) -> Result<Option<(Tick, Bytes)>> {
        let num_fragments = fragment.num_fragments.0;
        let fragment_index = fragment.fragment_id.0;
        if num_fragments == 0 {
            return Err(ChannelReceiveError::InvalidFragmentCount { num_fragments });
        }
        if fragment_index >= num_fragments {
            return Err(ChannelReceiveError::InvalidFragmentIndex {
                fragment_index,
                num_fragments,
            });
        }
        // OpenHL: refuse a count above the cap before anything is stored for it.
        let max_fragments = self.max_fragments();
        if num_fragments > max_fragments as u64 {
            return Err(ChannelReceiveError::FragmentCountTooLarge {
                num_fragments,
                max: max_fragments,
            });
        }
        let num_fragments = usize::try_from(num_fragments)
            .map_err(|_| ChannelReceiveError::FragmentedMessageSizeOverflow)?;
        let fragment_index = usize::try_from(fragment_index)
            .map_err(|_| ChannelReceiveError::FragmentedMessageSizeOverflow)?;
        // OpenHL: checks the fragment's size before a constructor is created for it.
        check_fragment_size(
            fragment_index,
            num_fragments,
            fragment.bytes.len(),
            self.fragment_size,
        )?;

        let message_id = fragment.message_id;
        let fragment_compression = fragment.compression;
        if !self.fragment_messages.contains_key(&message_id) {
            // OpenHL: bounds the number of half-received messages per channel.
            if self.fragment_messages.len() >= MAX_INCOMPLETE_FRAGMENTED_MESSAGES {
                if !self.evict_oldest {
                    return Err(ChannelReceiveError::TooManyIncompleteFragmentedMessages {
                        max: MAX_INCOMPLETE_FRAGMENTED_MESSAGES,
                    });
                }
                self.evict_oldest_except(None);
            }
            let constructor = FragmentConstructor::new(
                remote_sent_tick,
                num_fragments,
                self.fragment_size,
                self.next_seq,
            )?;
            self.next_seq += 1;
            self.fragment_messages.insert(message_id, constructor);
        }
        // OpenHL: bounds the bytes held for half-received messages per channel. A new fragment adds
        // its payload, a duplicate adds nothing.
        let is_new_fragment = self
            .fragment_messages
            .get(&message_id)
            .is_some_and(|c| c.num_fragments == num_fragments && !c.has_fragment(fragment_index));
        if is_new_fragment {
            let len = fragment.bytes.len();
            while self.buffered_bytes + len > MAX_INCOMPLETE_FRAGMENT_BYTES {
                // The second test never fails in practice: one message never holds more than
                // MAX_FRAGMENTED_MESSAGE_SIZE, so evicting the others always makes room.
                if !self.evict_oldest || !self.evict_oldest_except(Some(message_id)) {
                    return Err(ChannelReceiveError::IncompleteFragmentBytesExceeded {
                        max: MAX_INCOMPLETE_FRAGMENT_BYTES,
                    });
                }
            }
        }
        let fragment_message = self
            .fragment_messages
            .get_mut(&message_id)
            .expect("fragment constructor was just inserted");
        if fragment_message.num_fragments != num_fragments {
            return Err(ChannelReceiveError::FragmentCountMismatch {
                expected: fragment_message.num_fragments,
                actual: num_fragments,
            });
        }
        if let Some(fragment_compression) = fragment_compression {
            fragment_message.set_compression(fragment_compression)?;
        } else if fragment_index == 0 {
            return Err(ChannelReceiveError::MissingFragmentCompression);
        }

        // completed the fragmented message!
        // OpenHL: keeps `buffered_bytes` in step with what the constructor holds.
        let held_before = fragment_message.buffered_bytes;
        let received = fragment_message.receive_fragment(
            fragment_index,
            fragment.bytes.as_ref(),
            current_time,
        );
        self.buffered_bytes = self.buffered_bytes - held_before + fragment_message.buffered_bytes;
        if let Some(payload) = received? {
            let fragment_compression = fragment_message
                .compression
                .ok_or(ChannelReceiveError::MissingFragmentCompression)?;
            self.fragment_messages.remove(&message_id);
            let (tick, payload) = payload;
            return decompress_fragment_payload(fragment_compression, payload, compression)
                .map(|payload| Some((tick, payload)));
        }

        Ok(None)
    }
}

/// OpenHL: a non-final fragment carries exactly `fragment_size` bytes, the final one at most that.
/// These are the checks `FragmentConstructor::receive_fragment` made, run before anything is stored.
fn check_fragment_size(
    fragment_index: usize,
    num_fragments: usize,
    len: usize,
    fragment_size: usize,
) -> Result<()> {
    let is_last_fragment = fragment_index == num_fragments - 1;
    if !is_last_fragment && len != fragment_size {
        return Err(ChannelReceiveError::InvalidNonFinalFragmentSize {
            actual: len,
            expected: fragment_size,
        });
    }
    if is_last_fragment && len > fragment_size {
        return Err(ChannelReceiveError::InvalidFinalFragmentSize {
            actual: len,
            max: fragment_size,
        });
    }
    Ok(())
}

#[derive(Debug, Clone)]
/// Data structure to reconstruct a single fragmented message from individual fragments
pub struct FragmentConstructor {
    num_fragments: usize,
    fragment_size: usize,
    // OpenHL: the fragments received so far (index -> payload copy), instead of a `received` bitmap
    // and a `num_fragments * fragment_size` buffer allocated from the peer's declared count. Memory
    // grows only with the bytes that actually arrive.
    fragments: BTreeMap<usize, Vec<u8>>,
    // OpenHL: payload bytes held in `fragments`.
    buffered_bytes: usize,
    // OpenHL: insertion order in the owning `FragmentReceiver` (oldest = smallest).
    seq: u64,

    tick: Tick,
    compression: Option<FragmentCompression>,
    last_received: Option<Duration>,
}

impl FragmentConstructor {
    // OpenHL: takes the receiver's insertion counter and allocates nothing up front.
    pub fn new(tick: Tick, num_fragments: usize, fragment_size: usize, seq: u64) -> Result<Self> {
        num_fragments
            .checked_mul(fragment_size)
            .ok_or(ChannelReceiveError::FragmentedMessageSizeOverflow)?;
        Ok(Self {
            num_fragments,
            fragment_size,
            fragments: BTreeMap::new(),
            buffered_bytes: 0,
            seq,
            tick,
            compression: None,
            last_received: None,
        })
    }

    /// OpenHL: whether fragment `fragment_index` was already received.
    fn has_fragment(&self, fragment_index: usize) -> bool {
        self.fragments.contains_key(&fragment_index)
    }

    pub fn set_compression(&mut self, compression: FragmentCompression) -> Result<()> {
        if let Some(expected) = self.compression {
            if expected != compression {
                return Err(ChannelReceiveError::FragmentCompressionMismatch {
                    expected: expected.as_str(),
                    actual: compression.as_str(),
                });
            }
        } else {
            self.compression = Some(compression);
        }
        Ok(())
    }

    pub fn receive_fragment(
        &mut self,
        fragment_index: usize,
        bytes: &[u8],
        received_time: Option<Duration>,
    ) -> Result<Option<(Tick, Bytes)>> {
        self.last_received = received_time;

        // OpenHL: index and size are validated here too (the receiver checks them first).
        if fragment_index >= self.num_fragments {
            return Err(ChannelReceiveError::InvalidFragmentIndex {
                fragment_index: fragment_index as u64,
                num_fragments: self.num_fragments as u64,
            });
        }
        check_fragment_size(
            fragment_index,
            self.num_fragments,
            bytes.len(),
            self.fragment_size,
        )?;

        // OpenHL: stores the fragment as it arrives (a duplicate is ignored, as before).
        if let alloc::collections::btree_map::Entry::Vacant(slot) =
            self.fragments.entry(fragment_index)
        {
            slot.insert(bytes.to_vec());
            self.buffered_bytes += bytes.len();
        }

        if self.fragments.len() == self.num_fragments {
            trace!("Received all fragments!");
            // OpenHL: concatenates in index order; the length is what actually arrived.
            let mut payload = Vec::with_capacity(self.buffered_bytes);
            for part in core::mem::take(&mut self.fragments).into_values() {
                payload.extend_from_slice(&part);
            }
            self.buffered_bytes = 0;
            return Ok(Some((self.tick, payload.into())));
        }

        Ok(None)
    }
}

fn decompress_fragment_payload(
    compression: FragmentCompression,
    payload: Bytes,
    config: CompressionConfig,
) -> Result<Bytes> {
    match compression {
        FragmentCompression::None => Ok(payload),
        FragmentCompression::Lz4 => {
            let config = config_for_fragment_compression(compression, config)?;
            decompress_payload(payload.as_ref(), config)
                .map(Bytes::from)
                .map_err(map_fragment_decompression_error)
        }
    }
}

fn config_for_fragment_compression(
    compression: FragmentCompression,
    config: CompressionConfig,
) -> Result<CompressionConfig> {
    match compression {
        FragmentCompression::None => Ok(config),
        FragmentCompression::Lz4 => {
            #[cfg(feature = "compression_lz4")]
            {
                if config.algorithm == Some(CompressionAlgorithm::Lz4) {
                    Ok(config)
                } else {
                    Err(ChannelReceiveError::UnsupportedFragmentCompression {
                        compression: compression.as_str(),
                    })
                }
            }
            #[cfg(not(feature = "compression_lz4"))]
            {
                Err(ChannelReceiveError::UnsupportedFragmentCompression {
                    compression: compression.as_str(),
                })
            }
        }
    }
}

fn map_fragment_decompression_error(error: PacketError) -> ChannelReceiveError {
    match error {
        PacketError::UnsupportedCompression => {
            ChannelReceiveError::UnsupportedFragmentCompression {
                compression: FragmentCompression::Lz4.as_str(),
            }
        }
        PacketError::DecompressionFailed => ChannelReceiveError::FragmentDecompressionFailed,
        PacketError::DecompressedPayloadTooLarge { actual, limit } => {
            ChannelReceiveError::FragmentDecompressedPayloadTooLarge { actual, limit }
        }
        _ => ChannelReceiveError::FragmentDecompressionFailed,
    }
}

#[cfg(test)]
mod tests {
    use crate::channel::fragments::FragmentSender;
    #[cfg(feature = "compression_lz4")]
    use crate::packet::compression::CompressionScratch;

    use super::*;
    // OpenHL: `vec!` moved out of the module's imports (see the top of the file).
    use alloc::vec;

    // OpenHL: tests for the reassembly caps.
    use crate::packet::message::FragmentIndex;

    fn fragment(id: u16, index: u64, count: u64, len: usize) -> FragmentData {
        FragmentData {
            message_id: MessageId(id),
            fragment_id: FragmentIndex(index),
            num_fragments: FragmentIndex(count),
            compression: (index == 0).then_some(FragmentCompression::None),
            bytes: Bytes::from(vec![index as u8; len]),
        }
    }

    fn recv(receiver: &mut FragmentReceiver, f: FragmentData) -> Result<Option<(Tick, Bytes)>> {
        receiver.receive_fragment(f, Tick(0), None, CompressionConfig::DISABLED)
    }

    /// Deterministic pseudo-random bytes, so a misplaced fragment changes the result.
    fn noise(len: usize) -> Bytes {
        let mut x = 0x9e37_79b9_u32;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect::<Vec<u8>>()
            .into()
    }

    #[test]
    fn huge_fragment_count_is_refused_before_allocating() {
        let mut receiver = FragmentReceiver::new();
        // Before the patch this asked for 2^40 * FRAGMENT_SIZE bytes and aborted the process.
        for count in [1u64 << 40, u64::MAX >> 2, (receiver.max_fragments() + 1) as u64] {
            let result = recv(&mut receiver, fragment(0, 0, count, FRAGMENT_SIZE));
            assert!(
                matches!(result, Err(ChannelReceiveError::FragmentCountTooLarge { .. })),
                "{result:?}"
            );
        }
        assert!(receiver.fragment_messages.is_empty());
        assert_eq!(receiver.buffered_bytes, 0);

        // The largest allowed count stores only what arrived: one fragment.
        let max = receiver.max_fragments() as u64;
        assert_eq!(
            recv(&mut receiver, fragment(1, 5, max, FRAGMENT_SIZE)).unwrap(),
            None
        );
        assert_eq!(receiver.buffered_bytes, FRAGMENT_SIZE);
        let held = receiver.fragment_messages.get(&MessageId(1)).unwrap();
        assert_eq!(held.fragments.len(), 1);
    }

    #[test]
    fn reliable_receiver_refuses_past_the_incomplete_message_cap() {
        let mut receiver = FragmentReceiver::new(); // evict_oldest = false: reliable channels
        for id in 0..MAX_INCOMPLETE_FRAGMENTED_MESSAGES as u16 {
            assert_eq!(recv(&mut receiver, fragment(id, 0, 3, FRAGMENT_SIZE)).unwrap(), None);
        }
        let result = recv(&mut receiver, fragment(u16::MAX, 0, 3, FRAGMENT_SIZE));
        assert!(
            matches!(
                result,
                Err(ChannelReceiveError::TooManyIncompleteFragmentedMessages { .. })
            ),
            "{result:?}"
        );
        assert_eq!(
            receiver.fragment_messages.len(),
            MAX_INCOMPLETE_FRAGMENTED_MESSAGES
        );
        assert_eq!(
            receiver.buffered_bytes,
            MAX_INCOMPLETE_FRAGMENTED_MESSAGES * FRAGMENT_SIZE
        );
        // Messages already in progress still complete.
        recv(&mut receiver, fragment(7, 1, 3, FRAGMENT_SIZE)).unwrap();
        assert!(recv(&mut receiver, fragment(7, 2, 3, 10)).unwrap().is_some());
        assert_eq!(
            receiver.buffered_bytes,
            (MAX_INCOMPLETE_FRAGMENTED_MESSAGES - 1) * FRAGMENT_SIZE
        );
    }

    #[test]
    fn reliable_receiver_refuses_past_the_byte_budget() {
        let mut receiver = FragmentReceiver::new();
        let max = receiver.max_fragments() as u64;
        let per_message = 100; // fragments sent per message, never the last one
        let mut sent = 0usize;
        let mut refused = false;
        'outer: for id in 0..u16::MAX {
            for index in 0..per_message {
                match recv(&mut receiver, fragment(id, index, max, FRAGMENT_SIZE)) {
                    Ok(None) => sent += FRAGMENT_SIZE,
                    Err(ChannelReceiveError::IncompleteFragmentBytesExceeded { .. }) => {
                        refused = true;
                        break 'outer;
                    }
                    other => panic!("{other:?}"),
                }
            }
        }
        assert!(refused);
        assert_eq!(receiver.buffered_bytes, sent);
        assert!(sent <= MAX_INCOMPLETE_FRAGMENT_BYTES);
        assert!(sent + FRAGMENT_SIZE > MAX_INCOMPLETE_FRAGMENT_BYTES);
    }

    #[test]
    fn unreliable_receiver_stays_bounded_by_evicting_the_oldest() {
        let mut receiver = FragmentReceiver::new();
        receiver.set_evict_oldest(true);
        let max = receiver.max_fragments() as u64;
        // Ten thousand never-finished messages (wrapping ids), 1..=20 full fragments each.
        for n in 0..10_000u32 {
            let id = n as u16;
            for index in 0..(n % 20 + 1) as u64 {
                assert_eq!(
                    recv(&mut receiver, fragment(id, index, max, FRAGMENT_SIZE)).unwrap(),
                    None
                );
                assert!(receiver.fragment_messages.len() <= MAX_INCOMPLETE_FRAGMENTED_MESSAGES);
                assert!(receiver.buffered_bytes <= MAX_INCOMPLETE_FRAGMENT_BYTES);
            }
        }
        let held: usize = receiver
            .fragment_messages
            .values()
            .map(|c| c.buffered_bytes)
            .sum();
        assert_eq!(held, receiver.buffered_bytes);
        // The newest message survived eviction.
        assert!(receiver.fragment_messages.contains_key(&MessageId(9_999)));

        // Large messages hit the byte budget instead: 30 x 1000 full fragments (~33 MB sent).
        for id in 20_000..20_030u16 {
            for index in 0..1000 {
                assert_eq!(
                    recv(&mut receiver, fragment(id, index, max, FRAGMENT_SIZE)).unwrap(),
                    None
                );
                assert!(receiver.buffered_bytes <= MAX_INCOMPLETE_FRAGMENT_BYTES);
            }
        }
        assert!(receiver.buffered_bytes + FRAGMENT_SIZE * 1000 > MAX_INCOMPLETE_FRAGMENT_BYTES);
        assert_eq!(
            receiver
                .fragment_messages
                .get(&MessageId(20_029))
                .unwrap()
                .fragments
                .len(),
            1000
        );

        // The 3 s expiry of unreliable channels releases the bytes too.
        receiver.fragment_messages.values_mut().for_each(|c| {
            c.last_received = Some(Duration::from_secs(1));
        });
        receiver.cleanup(Duration::from_secs(2));
        assert!(receiver.fragment_messages.is_empty());
        assert_eq!(receiver.buffered_bytes, 0);
    }

    #[test]
    fn mismatched_counts_indices_and_sizes_are_refused() {
        let mut receiver = FragmentReceiver::new();
        let err = |r: Result<Option<(Tick, Bytes)>>| r.unwrap_err();
        assert!(matches!(
            err(recv(&mut receiver, fragment(0, 0, 0, FRAGMENT_SIZE))),
            ChannelReceiveError::InvalidFragmentCount { .. }
        ));
        assert!(matches!(
            err(recv(&mut receiver, fragment(0, 3, 3, FRAGMENT_SIZE))),
            ChannelReceiveError::InvalidFragmentIndex { .. }
        ));
        assert!(matches!(
            err(recv(&mut receiver, fragment(0, 0, 3, FRAGMENT_SIZE - 1))),
            ChannelReceiveError::InvalidNonFinalFragmentSize { .. }
        ));
        assert!(matches!(
            err(recv(&mut receiver, fragment(0, 2, 3, FRAGMENT_SIZE + 1))),
            ChannelReceiveError::InvalidFinalFragmentSize { .. }
        ));
        // None of those stored anything.
        assert!(receiver.fragment_messages.is_empty());
        assert_eq!(receiver.buffered_bytes, 0);

        // The same message id with another count.
        recv(&mut receiver, fragment(9, 0, 3, FRAGMENT_SIZE)).unwrap();
        assert!(matches!(
            err(recv(&mut receiver, fragment(9, 1, 4, FRAGMENT_SIZE))),
            ChannelReceiveError::FragmentCountMismatch { .. }
        ));
        // A duplicate adds no bytes.
        recv(&mut receiver, fragment(9, 0, 3, FRAGMENT_SIZE)).unwrap();
        assert_eq!(receiver.buffered_bytes, FRAGMENT_SIZE);
    }

    #[test]
    fn realistic_and_maximum_messages_reassemble_byte_exact() -> Result<()> {
        let max_len = FragmentReceiver::new().max_fragments() * FRAGMENT_SIZE;
        // 1.6 MB (OpenHL's whole join burst), the largest allowed message, and a short one.
        for (id, len) in [(1u16, 1_600_000usize), (2, max_len), (3, FRAGMENT_SIZE + 1)] {
            let message = noise(len);
            let mut fragments = FragmentSender::new().build_fragments(MessageId(id), message.clone());
            // Out of order (reversed, then every other one), with duplicates.
            fragments.reverse();
            let mut order: Vec<FragmentData> = fragments.iter().step_by(2).cloned().collect();
            order.extend(fragments.iter().cloned());
            for evict_oldest in [false, true] {
                let mut receiver = FragmentReceiver::new();
                receiver.set_evict_oldest(evict_oldest);
                let mut result = None;
                for f in order.iter().cloned() {
                    if let Some(done) = recv(&mut receiver, f)? {
                        assert!(result.is_none(), "completed twice");
                        result = Some(done);
                        break;
                    }
                }
                assert_eq!(result.map(|(_, bytes)| bytes), Some(message.clone()));
                assert!(receiver.fragment_messages.is_empty());
                assert_eq!(receiver.buffered_bytes, 0);
            }
        }

        // One fragment more than allowed is refused.
        let too_big = FragmentSender::new().build_fragments(MessageId(4), noise(max_len + 1));
        let mut receiver = FragmentReceiver::new();
        assert!(matches!(
            recv(&mut receiver, too_big[0].clone()),
            Err(ChannelReceiveError::FragmentCountTooLarge { .. })
        ));
        Ok(())
    }

    #[test]
    fn test_receiver() -> Result<()> {
        let mut receiver = FragmentReceiver::new();
        let num_bytes = (FRAGMENT_SIZE as f32 * 1.5) as usize;
        let message_bytes = Bytes::from(vec![1u8; num_bytes]);
        let fragments = FragmentSender::new().build_fragments(MessageId(0), message_bytes.clone());

        assert_eq!(
            receiver.receive_fragment(
                fragments[1].clone(),
                Tick(1),
                None,
                CompressionConfig::DISABLED
            )?,
            None
        );
        assert_eq!(
            receiver.receive_fragment(
                fragments[0].clone(),
                Tick(0),
                None,
                CompressionConfig::DISABLED
            )?,
            Some((Tick(1), message_bytes.clone()))
        );
        Ok(())
    }

    #[test]
    fn reassembles_out_of_order_fragments_with_non_default_size() -> Result<()> {
        let mut sender = FragmentSender::new();
        sender.set_fragment_size(37);
        let message_bytes = Bytes::from(vec![3u8; 100]);
        let fragments = sender.build_fragments(MessageId(4), message_bytes.clone());
        let mut receiver = FragmentReceiver::new();
        receiver.set_fragment_size(37);

        assert_eq!(fragments.len(), 3);
        assert_eq!(
            receiver.receive_fragment(
                fragments[2].clone(),
                Tick(2),
                None,
                CompressionConfig::DISABLED,
            )?,
            None
        );
        assert_eq!(
            receiver.receive_fragment(
                fragments[0].clone(),
                Tick(0),
                None,
                CompressionConfig::DISABLED,
            )?,
            None
        );
        assert_eq!(
            receiver.receive_fragment(
                fragments[1].clone(),
                Tick(1),
                None,
                CompressionConfig::DISABLED,
            )?,
            Some((Tick(2), message_bytes))
        );
        Ok(())
    }

    #[cfg(feature = "compression_lz4")]
    #[test]
    fn compressed_fragments_are_decompressed_after_reassembly() -> Result<()> {
        let compression = CompressionConfig {
            min_payload_size: 0,
            max_decompressed_payload_size: FRAGMENT_SIZE * 4,
            ..CompressionConfig::LZ4
        };
        let mut receiver = FragmentReceiver::new();
        let message_bytes = Bytes::from(vec![7u8; FRAGMENT_SIZE * 3]);
        let fragments = FragmentSender::new().build_fragments_for_message(
            MessageId(1),
            message_bytes.clone(),
            compression,
            &mut CompressionScratch::default(),
        );

        assert!(fragments.len() < 3);
        assert_eq!(fragments[0].compression, Some(FragmentCompression::Lz4));
        assert!(
            fragments
                .iter()
                .skip(1)
                .all(|fragment| fragment.compression.is_none())
        );

        let mut result = None;
        for (index, fragment) in fragments.into_iter().enumerate() {
            result = receiver.receive_fragment(fragment, Tick(index as u32), None, compression)?;
        }

        assert_eq!(result, Some((Tick(0), message_bytes)));
        Ok(())
    }
}
