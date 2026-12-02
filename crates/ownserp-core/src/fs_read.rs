use std::io::{self, Read};

pub(crate) fn read_capped(file: impl Read, cap: u64) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    file.take(cap.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok(u64::try_from(bytes.len())
        .is_ok_and(|len| len <= cap)
        .then_some(bytes))
}

pub(crate) fn read_capped_text(file: impl Read, cap: u64) -> io::Result<Option<String>> {
    read_capped(file, cap)?
        .map(|bytes| {
            String::from_utf8(bytes).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "stream did not contain valid UTF-8",
                )
            })
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_at_the_cap_is_kept_and_one_byte_more_is_refused() {
        assert_eq!(
            read_capped(&b"abcd"[..], 4).expect("read"),
            Some(b"abcd".to_vec())
        );
        assert_eq!(read_capped(&b"abcde"[..], 4).expect("read"), None);
        assert_eq!(read_capped(&b""[..], 0).expect("read"), Some(Vec::new()));
        assert_eq!(read_capped(&b"a"[..], 0).expect("read"), None);
    }

    #[test]
    fn a_capped_text_read_refuses_bytes_that_are_not_utf8() {
        assert_eq!(
            read_capped_text(&b"name = 1\n"[..], 64).expect("read"),
            Some("name = 1\n".to_owned())
        );
        assert_eq!(read_capped_text(&b"too long"[..], 3).expect("read"), None);
        let error = read_capped_text(&[b'a', 0xff][..], 64).expect_err("must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "stream did not contain valid UTF-8");
    }
}
