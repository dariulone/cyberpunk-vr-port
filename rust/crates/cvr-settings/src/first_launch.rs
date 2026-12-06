//! vrport.ini's first_launch, rewritten in place (the plugin's first launch, rust/crates/cvr-ffi/src/first_launch.rs).

const KEY: &[u8] = b"first_launch";
/// The C++ copy reads at most this much of vrport.ini.
const READ_LIMIT: usize = 16384 - 1;

/// vrport.ini with first_launch rewritten in place (only at the start of a line, so the word inside a comment cannot be
/// mistaken for the key), or appended when it is not there; nothing else of the file changes.
pub fn rewrite_flag(raw: &[u8], value: i32) -> Vec<u8> {
    let len = raw.len().min(READ_LIMIT);
    let raw = &raw[..len];
    // The C++ copy treats what it read as a C string.
    let buf = &raw[..raw.iter().position(|&b| b == 0).unwrap_or(raw.len())];
    let at = (0..buf.len()).find(|&p| (p == 0 || buf[p - 1] == b'\n') && buf[p..].starts_with(KEY));
    let mut out = Vec::with_capacity(buf.len() + 32);
    match at {
        Some(at) => {
            let tail = buf[at..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(buf.len(), |i| at + i);
            out.extend_from_slice(&buf[..at]);
            out.extend_from_slice(format!("first_launch={value}").as_bytes());
            out.extend_from_slice(&buf[tail..]);
        }
        None => {
            out.extend_from_slice(buf);
            if len != 0 && raw[len - 1] != b'\n' {
                out.push(b'\n');
            }
            out.extend_from_slice(format!("first_launch={value}\n").as_bytes());
        }
    }
    out
}

/// True unless a `first_launch=0` / `first_launch = 0` line sets it to 0 (`PollLiveControls`'s default is 1).
pub fn is_pending(raw: Option<&[u8]>) -> bool {
    let Some(raw) = raw else { return true };
    let slice = &raw[..raw.len().min(READ_LIMIT)];
    let buf = &slice[..slice.iter().position(|&b| b == 0 || b == 0x1A).unwrap_or(slice.len())];
    let (mut value, mut pos) = (1i32, 0usize);
    while pos < buf.len() {
        let rest = &buf[pos..];
        let take = rest.iter().position(|&b| b == b'\n').filter(|&n| n < 127).map_or_else(|| rest.len().min(127), |n| n + 1);
        let mut line = [0 as core::ffi::c_char; 128];
        for (d, &s) in line.iter_mut().zip(&rest[..take]) { *d = s as core::ffi::c_char; }
        pos += take;
        let mut parsed = 0i32;
        let out = [&raw mut parsed as *mut core::ffi::c_void];
        // SAFETY: `line` is NUL-terminated within 128 bytes and `parsed` is a valid i32 out-pointer.
        if unsafe { crate::crt::scan(line.as_ptr(), c"first_launch=%d", &out) == 1 || crate::crt::scan(line.as_ptr(), c"first_launch = %d", &out) == 1 } {
            value = parsed;
        }
    }
    value != 0
}

#[cfg(test)]
mod tests {
    use super::{is_pending, rewrite_flag};

    #[test]
    fn rewrites_the_key_at_a_line_start() {
        assert_eq!(
            rewrite_flag(b"a=1\nfirst_launch=1\nb=2\n", 0),
            b"a=1\nfirst_launch=0\nb=2\n"
        );
        assert_eq!(rewrite_flag(b"first_launch=1", 0), b"first_launch=0");
        assert_eq!(
            rewrite_flag(b"# first_launch=1\nfirst_launch = 1\r\nx", 0),
            b"# first_launch=1\nfirst_launch=0\nx"
        );
    }

    #[test]
    fn appends_the_key_when_missing() {
        assert_eq!(rewrite_flag(b"a=1", 0), b"a=1\nfirst_launch=0\n");
        assert_eq!(rewrite_flag(b"a=1\n", 0), b"a=1\nfirst_launch=0\n");
        assert_eq!(rewrite_flag(b"", 0), b"first_launch=0\n");
        assert_eq!(
            rewrite_flag(b"# first_launch\n", 0),
            b"# first_launch\nfirst_launch=0\n"
        );
    }

    #[test]
    fn is_pending_matches_vrport_ini_rules() {
        for raw in [None, Some(&b""[..]), Some(b"\xEF\xBB\xBFfirst_launch=0\n"), Some(b"first_launch=0\nfirst_launch = 1\n"), Some(b"# first_launch=1\n")] {
            assert!(is_pending(raw));
        }
        for raw in [b"first_launch=0".as_slice(), b"first_launch = 0\r\n", b"first_launch=1\nfirst_launch=0\n", b"first_launch=0\n\x1Afirst_launch=1\n", b"first_launch=0\n\0first_launch=1\n"] {
            assert!(!is_pending(Some(raw)));
        }
        let mut past_limit = b"first_launch=0\n".to_vec();
        past_limit.extend(std::iter::repeat_n(b'x', super::READ_LIMIT));
        past_limit.extend_from_slice(b"\nfirst_launch=1\n");
        assert!(!is_pending(Some(&past_limit)));
    }
}
