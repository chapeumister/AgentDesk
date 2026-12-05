#![cfg(windows)]
use windows::Win32::Globalization::GetOEMCP;

#[test]
fn quote_arg_follows_argv_rules() {
    use win::shell::quote_arg as q;
    assert_eq!(q("plain"), "plain");
    assert_eq!(q("a b"), r#""a b""#);
    assert_eq!(q(r"C:\dir with space\"), r#""C:\dir with space\\""#);
    assert_eq!(q(r#"say "hi""#), r#""say \"hi\"""#);
    assert_eq!(q(r#"a\"b"#), r#""a\\\"b""#);
    assert_eq!(q(""), r#""""#);
    assert_eq!(q(r"C:\nospace\"), r"C:\nospace\");
}

#[test]
fn oem_decoding() {
    assert_eq!(win::text::decode_oem(b"plain ascii"), "plain ascii");
    // 0x87 is c-cedilla in both CP437 and CP850.
    let cp = unsafe { GetOEMCP() };
    if cp == 437 || cp == 850 {
        assert_eq!(win::text::decode_oem(b"a\x87"), "a\u{e7}");
    }
    if cp == 850 {
        assert_eq!(win::text::decode_oem(b"a\xc6\x87o"), "a\u{e3}\u{e7}o");
    }
}

#[test]
fn move_no_replace_refuses_existing() {
    let d = std::env::temp_dir().join(format!("agentdesk-win-mv-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let (a, b, c) = (d.join("a"), d.join("b"), d.join("c"));
    std::fs::write(&a, "1").unwrap();
    std::fs::write(&b, "2").unwrap();
    let e = win::fs::move_no_replace(&a, &b).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "2");
    win::fs::move_no_replace(&a, &c).unwrap();
    assert!(c.exists() && !a.exists());
    let _ = std::fs::remove_dir_all(&d);
}
