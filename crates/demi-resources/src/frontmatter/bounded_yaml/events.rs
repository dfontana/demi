//! Early streaming guard using the *same* parser backend as serde_yaml_ng. Its Serde
//! deserializer buffers a whole document before calling our bounded visitor; reject excessive
//! syntactic depth/node counts here before that buffering, not with an ad hoc YAML scanner.

use std::mem::MaybeUninit;

use unsafe_libyaml as unsafe_yaml;

use super::{MAX_DEPTH, MAX_NODES};

struct Parser(*mut unsafe_yaml::yaml_parser_t);

impl Drop for Parser {
    fn drop(&mut self) {
        // SAFETY: constructed only after successful initialization, heap address stays stable,
        // and each parser is deleted exactly once, before its borrowed input leaves `check`.
        unsafe {
            unsafe_yaml::yaml_parser_delete(self.0);
            drop(Box::from_raw(self.0));
        }
    }
}

pub(super) fn check(header: &str) -> Result<(), ()> {
    // The only caller supplies a bounded UTF-8 header; enforce the byte bound here too.
    if header.len() > crate::FRONTMATTER_LIMIT_BYTES {
        return Err(());
    }
    let mut raw = Box::<unsafe_yaml::yaml_parser_t>::new_uninit();
    // SAFETY: initialize writes a complete parser into correctly aligned allocated storage.
    // Keep it boxed: set_input_string installs a callback pointing back to the parser itself.
    let parser = unsafe {
        if unsafe_yaml::yaml_parser_initialize(raw.as_mut_ptr()).fail {
            return Err(());
        }
        // Transfer sole ownership to the guard. Reuse this raw pointer without making fresh
        // mutable references that could invalidate the backend's stored self-pointer.
        Parser(Box::into_raw(raw.assume_init()))
    };
    // SAFETY: the initialized parser and immutable input remain valid at stable addresses
    // throughout this function. The local guard is dropped before the caller's header borrow.
    unsafe {
        unsafe_yaml::yaml_parser_set_encoding(parser.0, unsafe_yaml::YAML_UTF8_ENCODING);
        unsafe_yaml::yaml_parser_set_input_string(parser.0, header.as_ptr(), header.len() as u64);
    }
    let mut depth = 0usize;
    let mut nodes = 0usize;
    loop {
        let mut event = MaybeUninit::<unsafe_yaml::yaml_event_t>::uninit();
        // SAFETY: parser is initialized, input is live, and parse writes an event on success.
        // No event data/union pointers escape; delete successful events exactly once before
        // any early return. Failed parses own no event allocations (backend API contract).
        let kind = unsafe {
            if unsafe_yaml::yaml_parser_parse(parser.0, event.as_mut_ptr()).fail {
                return Err(());
            }
            let mut event = event.assume_init();
            let kind = event.type_;
            unsafe_yaml::yaml_event_delete(&mut event);
            kind
        };
        match kind {
            unsafe_yaml::YAML_SEQUENCE_START_EVENT | unsafe_yaml::YAML_MAPPING_START_EVENT => {
                depth += 1;
                nodes += 1;
            }
            unsafe_yaml::YAML_SCALAR_EVENT | unsafe_yaml::YAML_ALIAS_EVENT => nodes += 1,
            unsafe_yaml::YAML_SEQUENCE_END_EVENT | unsafe_yaml::YAML_MAPPING_END_EVENT => {
                depth = depth.checked_sub(1).ok_or(())?;
            }
            unsafe_yaml::YAML_STREAM_END_EVENT => return Ok(()),
            _ => {}
        }
        // Root depth is zero in the Serde seed, whereas this counts open containers.
        if depth > MAX_DEPTH + 1 || nodes > MAX_NODES {
            return Err(());
        }
    }
}
