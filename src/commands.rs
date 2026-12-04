//! Adds the proxy's `/server` command to the command tree each backend sends, so the
//! client knows it (no red text) and asks the proxy for tab completions.

use crate::protocol::{Reader, Writer};

/// Node flags (Brigadier wire format).
const TYPE_LITERAL: u8 = 0x01;
const TYPE_ARGUMENT: u8 = 0x02;
const EXECUTABLE: u8 = 0x04;
const REDIRECT: u8 = 0x08;
const HAS_SUGGESTIONS: u8 = 0x10;
const TYPE_MASK: u8 = 0x03;

/// `brigadier:string` has id 5 in every supported version; property 0 = single word.
const PARSER_STRING: i32 = 5;

/// Returns a copy of a Commands packet payload with `/server [name]` added under the
/// root. Returns `None` (forward unchanged) if the packet isn't in the expected shape.
pub fn inject_server_command(data: &[u8]) -> Option<Vec<u8>> {
    inject_commands(data, &["server"])
}

/// Returns a copy of a Commands packet payload with the given proxy commands added under
/// the root. `/server` gets an optional single-word argument; every other command gets an
/// optional greedy-string argument (`brigadier:string` property 2) with
/// `minecraft:ask_server` suggestions. Returns `None` if `commands` is empty or the
/// packet isn't in the expected shape.
///
/// Vanilla and Paper serialize the tree breadth-first from the root, so the root is
/// node 0 and the trailing root index is 0. That lets us rewrite only the root node and
/// append our nodes without parsing every argument type.
pub fn inject_commands<S: AsRef<str>>(data: &[u8], commands: &[S]) -> Option<Vec<u8>> {
    if commands.is_empty() || data.last() != Some(&0) {
        return None;
    }
    let mut r = Reader::new(data);
    let count = r.varint().ok()?;
    let flags = r.bytes(1).ok()?[0];
    if flags & TYPE_MASK != 0 || flags & REDIRECT != 0 {
        return None;
    }
    let n = r.varint().ok()?;
    let mut children = Vec::with_capacity(n as usize + commands.len());
    for _ in 0..n {
        children.push(r.varint().ok()?);
    }
    let rest = r.remaining();
    let other_nodes = &rest[..rest.len() - 1];

    let added = i32::try_from(commands.len()).ok()?.checked_mul(2)?;
    let mut w = Writer::new();
    w.varint(count.checked_add(added)?);
    // root
    w.bytes(&[flags])
        .varint(children.len() as i32 + commands.len() as i32);
    for c in &children {
        w.varint(*c);
    }
    for i in 0..commands.len() {
        w.varint(count + (i as i32) * 2);
    }
    // every other node, untouched
    w.bytes(other_nodes);
    // appended proxy commands
    for (i, cmd) in commands.iter().enumerate() {
        let cmd = cmd.as_ref();
        let argument = count + (i as i32) * 2 + 1;
        let (arg_name, string_prop) = if cmd == "server" {
            ("server", 0)
        } else {
            ("args", 2)
        };
        w.bytes(&[TYPE_LITERAL | EXECUTABLE])
            .varint(1)
            .varint(argument)
            .string(cmd);
        w.bytes(&[TYPE_ARGUMENT | EXECUTABLE | HAS_SUGGESTIONS])
            .varint(0)
            .string(arg_name)
            .varint(PARSER_STRING)
            .varint(string_prop)
            .string("minecraft:ask_server");
    }
    // root index
    w.varint(0);
    Some(w.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Root (children [1]) + literal "spawn".
    fn tree() -> Vec<u8> {
        let mut w = Writer::new();
        w.varint(2);
        w.bytes(&[0x00]).varint(1).varint(1);
        w.bytes(&[TYPE_LITERAL | EXECUTABLE])
            .varint(0)
            .string("spawn");
        w.varint(0);
        w.0
    }

    #[test]
    fn adds_server_under_root() {
        let out = inject_server_command(&tree()).unwrap();
        let mut r = Reader::new(&out);
        assert_eq!(r.varint().unwrap(), 4);
        assert_eq!(r.bytes(1).unwrap()[0], 0x00);
        assert_eq!(r.varint().unwrap(), 2);
        assert_eq!((r.varint().unwrap(), r.varint().unwrap()), (1, 2));
        // spawn
        assert_eq!(r.bytes(1).unwrap()[0], 0x05);
        assert_eq!(r.varint().unwrap(), 0);
        assert_eq!(r.string(32).unwrap(), "spawn");
        // server literal -> argument
        assert_eq!(r.bytes(1).unwrap()[0], 0x05);
        assert_eq!((r.varint().unwrap(), r.varint().unwrap()), (1, 3));
        assert_eq!(r.string(32).unwrap(), "server");
        // argument
        assert_eq!(r.bytes(1).unwrap()[0], 0x16);
        assert_eq!(r.varint().unwrap(), 0);
        assert_eq!(r.string(32).unwrap(), "server");
        assert_eq!((r.varint().unwrap(), r.varint().unwrap()), (5, 0));
        assert_eq!(r.string(64).unwrap(), "minecraft:ask_server");
        assert_eq!(r.varint().unwrap(), 0);
        assert!(r.remaining().is_empty());
    }

    #[test]
    fn leaves_unexpected_shapes_alone() {
        let mut t = tree();
        *t.last_mut().unwrap() = 1; // root not first
        assert!(inject_server_command(&t).is_none());
    }

    #[test]
    fn adds_multiple_commands_under_root() {
        assert!(inject_commands(&tree(), &Vec::<&str>::new()).is_none());

        let cmds = ["server", "send", "perm", "ping"];
        let out = inject_commands(&tree(), &cmds).unwrap();
        let mut r = Reader::new(&out);
        assert_eq!(r.varint().unwrap(), 2 + 4 * 2);
        assert_eq!(r.bytes(1).unwrap()[0], 0x00);
        assert_eq!(r.varint().unwrap(), 5);
        assert_eq!(r.varint().unwrap(), 1); // existing "spawn"
        assert_eq!(r.varint().unwrap(), 2); // server
        assert_eq!(r.varint().unwrap(), 4); // send
        assert_eq!(r.varint().unwrap(), 6); // perm
        assert_eq!(r.varint().unwrap(), 8); // ping

        // spawn
        assert_eq!(r.bytes(1).unwrap()[0], 0x05);
        assert_eq!(r.varint().unwrap(), 0);
        assert_eq!(r.string(32).unwrap(), "spawn");

        for (i, &name) in cmds.iter().enumerate() {
            let arg_idx = 2 + (i as i32) * 2 + 1;
            assert_eq!(r.bytes(1).unwrap()[0], 0x05);
            assert_eq!((r.varint().unwrap(), r.varint().unwrap()), (1, arg_idx));
            assert_eq!(r.string(32).unwrap(), name);

            assert_eq!(r.bytes(1).unwrap()[0], 0x16);
            assert_eq!(r.varint().unwrap(), 0);
            let expected_arg = if name == "server" { "server" } else { "args" };
            let expected_prop = if name == "server" { 0 } else { 2 };
            assert_eq!(r.string(32).unwrap(), expected_arg);
            assert_eq!(
                (r.varint().unwrap(), r.varint().unwrap()),
                (5, expected_prop)
            );
            assert_eq!(r.string(64).unwrap(), "minecraft:ask_server");
        }
        assert_eq!(r.varint().unwrap(), 0);
        assert!(r.remaining().is_empty());
    }
}
