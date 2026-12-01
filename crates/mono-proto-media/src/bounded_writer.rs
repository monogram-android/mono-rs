//! Sequential output validation; not yet an integrated download API.
use std::io::{self, Write};

/// Accepts whole chunks up to an exact advertised total. An I/O failure is
/// terminal because the underlying writer may already contain a partial chunk.
pub struct BoundedWriter<W> {
    inner: W,
    remaining: u64,
    failed: bool,
}

impl<W: Write> BoundedWriter<W> {
    pub fn new(inner: W, advertised: u64, cap: u64) -> io::Result<Self> {
        if advertised == 0 || advertised > cap {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid advertised length",
            ));
        }
        Ok(Self {
            inner,
            remaining: advertised,
            failed: false,
        })
    }

    pub fn write_chunk(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.check_state()?;
        let remaining = u64::try_from(bytes.len())
            .ok()
            .and_then(|n| self.remaining.checked_sub(n))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "chunk exceeds advertised length",
                )
            })?;
        if let Err(error) = self.inner.write_all(bytes) {
            self.failed = true;
            return Err(error);
        }
        self.remaining = remaining;
        Ok(())
    }

    fn check_state(&self) -> io::Result<()> {
        if self.failed {
            Err(io::Error::other("writer previously failed"))
        } else {
            Ok(())
        }
    }

    /// Checks completeness without flushing or otherwise modifying the sink.
    pub fn finish(self) -> io::Result<W> {
        self.check_state()?;
        if self.remaining != 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short output"));
        }
        Ok(self.inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn bounds_and_short_output() {
        for n in [0, 4] {
            assert!(BoundedWriter::new(Cursor::new(Vec::new()), n, 3).is_err());
        }
        let mut w = BoundedWriter::new(Cursor::new(Vec::new()), 3, 3).unwrap();
        w.write_chunk(b"ab").unwrap();
        assert_eq!(w.finish().unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn rejects_whole_chunks() {
        let mut w = BoundedWriter::new(Cursor::new(Vec::new()), 3, 3).unwrap();
        assert!(w.write_chunk(b"xxxx").is_err());
        w.write_chunk(b"ab").unwrap();
        assert!(w.write_chunk(b"xx").is_err());
        w.write_chunk(b"c").unwrap();
        assert_eq!(w.finish().unwrap().into_inner(), b"abc");
    }

    #[test]
    fn partial_failure_is_terminal() {
        struct Fail(Cursor<Vec<u8>>);
        impl Write for Fail {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.0.position() == 0 {
                    self.0.write(&buf[..1])
                } else {
                    Err(io::Error::from_raw_os_error(42))
                }
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut sink = Fail(Cursor::new(Vec::new()));
        let mut w = BoundedWriter::new(&mut sink, 2, 2).unwrap();
        assert_eq!(w.write_chunk(b"ab").unwrap_err().raw_os_error(), Some(42));
        assert!(w.write_chunk(b"").is_err());
        assert!(w.finish().is_err());
        assert_eq!(sink.0.into_inner(), b"a");
    }
}
