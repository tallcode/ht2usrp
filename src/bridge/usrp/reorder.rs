//! Restore small inversions without sorting unrelated ASL sessions together.
use super::Packet;

// No extra receive tick. Across batches the sequence tracker holds a single
// forward voice until its missing predecessor or a live successor arrives.
pub(super) fn nearby(batch: &mut [Packet]) {
    for i in 1..batch.len() {
        for j in (i.saturating_sub(2)..i).rev() {
            if !(1..=2).contains(&batch[j].seq.wrapping_sub(batch[j + 1].seq)) {
                break;
            }
            batch.swap(j, j + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unkey_precedes_next_speech_including_at_wrap() {
        for n in [12, u32::MAX] {
            let mut batch = [
                Packet {
                    seq: n.wrapping_add(1),
                    voice: Some([1; 320]),
                },
                Packet {
                    seq: n.wrapping_add(2),
                    voice: Some([2; 320]),
                },
                Packet {
                    seq: n,
                    voice: None,
                },
            ];
            nearby(&mut batch);
            assert!(batch[0].voice.is_none());
            assert_eq!(batch[1].seq, n.wrapping_add(1));
        }
    }
}
