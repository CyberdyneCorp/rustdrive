//! Sending a component in pieces that fit a frame, and putting it back together.

use bytes::{Bytes, BytesMut};

use crate::messages::CallerMessage;

/// The largest `ComponentPart`: its base64 (4/3 larger) plus JSON stays under
/// [`crate::MAX_FRAME`].
pub const MAX_CHUNK_BYTES: usize = 768 * 1024;

/// `data` as `ComponentPart` messages, in order.
pub fn parts(data: &Bytes) -> impl Iterator<Item = CallerMessage> + '_ {
    (0..data.len())
        .step_by(MAX_CHUNK_BYTES)
        .map(move |start| CallerMessage::ComponentPart {
            data: data.slice(start..(start + MAX_CHUNK_BYTES).min(data.len())),
        })
}

/// Collects the parts of a component announced with `size`.
#[derive(Debug)]
pub struct Assembler {
    expected: u64,
    data: BytesMut,
}

/// Why a component's parts do not add up.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AssembleError {
    #[error("the component is larger than {max} bytes")]
    TooLarge { max: u64 },
    #[error("a part is larger than {MAX_CHUNK_BYTES} bytes")]
    PartTooLarge,
    #[error("the parts exceed the announced size")]
    Overrun,
}

impl Assembler {
    /// Expects `size` bytes, refusing more than `max`.
    pub fn new(size: u64, max: u64) -> Result<Self, AssembleError> {
        if size > max {
            return Err(AssembleError::TooLarge { max });
        }
        let capacity = usize::try_from(size).unwrap_or(0);
        Ok(Self {
            expected: size,
            data: BytesMut::with_capacity(capacity),
        })
    }

    /// Adds a part; `Some` with the whole component once it is complete.
    pub fn push(&mut self, part: &[u8]) -> Result<Option<Bytes>, AssembleError> {
        if part.len() > MAX_CHUNK_BYTES {
            return Err(AssembleError::PartTooLarge);
        }
        if (self.data.len() + part.len()) as u64 > self.expected {
            return Err(AssembleError::Overrun);
        }
        self.data.extend_from_slice(part);
        Ok(self.is_complete().then(|| self.data.split().freeze()))
    }

    fn is_complete(&self) -> bool {
        self.data.len() as u64 == self.expected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data_of(message: CallerMessage) -> Bytes {
        match message {
            CallerMessage::ComponentPart { data } => data,
            other => panic!("not a part: {other:?}"),
        }
    }

    #[test]
    fn a_component_goes_out_in_parts_and_comes_back_whole() {
        let wasm = Bytes::from(
            (0..2 * MAX_CHUNK_BYTES + 10)
                .map(|i| u8::try_from(i % 251).unwrap())
                .collect::<Vec<_>>(),
        );
        let sent: Vec<Bytes> = parts(&wasm).map(data_of).collect();
        assert_eq!(sent.len(), 3);
        assert!(sent.iter().all(|p| p.len() <= MAX_CHUNK_BYTES));

        let mut assembler = Assembler::new(wasm.len() as u64, 16 * 1024 * 1024).unwrap();
        let mut whole = None;
        for part in &sent {
            whole = assembler.push(part).unwrap();
        }
        assert_eq!(whole, Some(wasm));
    }

    #[test]
    fn sizes_are_enforced() {
        assert_eq!(
            Assembler::new(11, 10).unwrap_err(),
            AssembleError::TooLarge { max: 10 }
        );
        let mut assembler = Assembler::new(3, 10).unwrap();
        assert_eq!(assembler.push(b"ab").unwrap(), None);
        assert_eq!(assembler.push(b"cd").unwrap_err(), AssembleError::Overrun);
        let mut empty = Assembler::new(0, 10).unwrap();
        assert_eq!(empty.push(b"").unwrap(), Some(Bytes::new()));
        assert_eq!(parts(&Bytes::new()).count(), 0);
    }
}
