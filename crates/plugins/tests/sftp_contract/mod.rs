// What every `SftpConn` does (the trait's documentation, as checks), for each implementation: the
// fake of `tests/sftp.rs` and the app's real connection (`lcc-engine`, `cmd/plugin_sftp.rs`, which
// `include!`s this file, hence no inner doc comment).

use lcc_plugins::sftp::SftpConn;

/// Runs the checks in the empty folder `dir`, which must be there.
pub fn conn_contract(conn: &mut dyn SftpConn, dir: &str) {
    let p = |name: &str| format!("{dir}/{name}");
    assert_eq!(conn.stat(&p("missing")).unwrap(), None, "a path with nothing at it is not an error");
    conn.mkdir(&p("sub")).unwrap();
    assert!(conn.mkdir(&p("sub")).is_err(), "making a folder that is there fails");
    assert_eq!(conn.stat(&p("sub")).unwrap().map(|s| s.dir), Some(true));
    let mut sent = |n: &str, data: &[u8], overwrite: bool| conn.upload(&mut std::io::Cursor::new(data.to_vec()), &p(n), overwrite, &mut |_| true);
    assert_eq!(sent("b.txt", b"bb", false), Ok(2), "an upload answers the bytes it sent");
    assert!(sent("b.txt", b"x", false).is_err(), "nothing at the name is replaced without `overwrite`");
    assert_eq!(sent("b.txt", b"bbb", true), Ok(3));
    assert_eq!(sent("a.txt", b"a", false), Ok(1));
    assert_eq!(sent("c.txt", b"c", false), Ok(1));
    assert_eq!(conn.stat(&p("b.txt")).unwrap().map(|s| (s.dir, s.size)), Some((false, 3)));
    let names = |conn: &mut dyn SftpConn, max: usize| conn.list(dir, max).unwrap().into_iter().map(|e| e.name).collect::<Vec<_>>();
    assert_eq!(names(conn, 100), ["a.txt", "b.txt", "c.txt", "sub"], "sorted by name");
    let cut = names(conn, 2);
    assert_eq!(cut.len(), 2, "at most `max`");
    assert!(cut.windows(2).all(|w| w[0] <= w[1]), "what is kept is sorted: {cut:?}");
    assert!(conn.list(&p("missing"), 10).is_err(), "a folder that isn't there");
    assert!(conn.rename(&p("a.txt"), &p("b.txt"), false).is_err(), "a rename onto a file fails without `replace`");
    conn.rename(&p("a.txt"), &p("b.txt"), true).unwrap();
    assert_eq!(conn.stat(&p("a.txt")).unwrap(), None);
    let mut got = Vec::new();
    assert_eq!(conn.download(&p("b.txt"), &mut got, &mut |_| true), Ok(1), "a download answers the bytes it got");
    assert_eq!(got, b"a");
    assert!(conn.upload(&mut std::io::Cursor::new(b"zz".to_vec()), &p("z.txt"), false, &mut |_| false).is_err(), "a tick that says stop stops it");
    assert_eq!(conn.stat(&p("z.txt")).unwrap(), None, "and leaves nothing");
    conn.remove(&p("b.txt"), false).unwrap();
    conn.remove(&p("sub"), true).unwrap();
    assert!(conn.remove(&p("sub"), true).is_err(), "removing what isn't there fails");
}
