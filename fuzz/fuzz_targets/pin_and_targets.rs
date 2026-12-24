#![no_main]

use arbitrary::Arbitrary;
use lab_qemu_resolver::profile::{parse_ldd_version, interpret_pin, PinSpec};
use lab_qemu_resolver::{Component, HostTarget};
use libfuzzer_sys::fuzz_target;

// Pin interpretation (byte-index slicing!), target/component parsing,
// and glibc version scraping on hostile strings: never panic; parsed
// values round-trip through their canonical spellings.
fuzz_target!(|data: &[u8]| {
    let mut u = arbitrary::Unstructured::new(data);
    let s: String = u.arbitrary().unwrap_or_default();

    for comp in Component::all() {
        let spec = interpret_pin(comp, &s);
        // Every spec's ref payload derives from the pin text without
        // panicking on non-ASCII boundaries (slicing bug class).
        let payload = match &spec {
            PinSpec::Exact(t) | PinSpec::Series(t) | PinSpec::StreamLatest(t) => t.as_str(),
        };
        let _ = payload.len();
        assert_eq!(Component::parse(comp.as_str()).unwrap(), comp);
    }

    if let Ok(t) = HostTarget::parse(&s) {
        assert_eq!(HostTarget::parse(t.as_str()).unwrap(), t, "target round-trip: {s:?}");
        let _ = t.qemu_system_name();
        let _ = t.qemu_img_name();
        let _ = t.wimlib_imagex_name();
    }
    if let Ok(c) = Component::parse(&s) {
        assert_eq!(Component::parse(c.as_str()).unwrap(), c, "component round-trip: {s:?}");
    }

    // ldd scraping contract: the version is the trailing token after
    // the LAST ')' on line 1 (the parenthesized vendor banner — e.g.
    // `ldd (Buildroot 2024.02) 2.31` — must never supply the numbers).
    // Oracle mirrors that spec independently of the implementation.
    fn ldd_oracle(text: &str) -> Option<(u32, u32)> {
        let line = text.lines().next()?;
        let tail = line.rsplit_once(')').map(|(_, rest)| rest).unwrap_or(line);
        let token = tail.split_whitespace().last()?;
        let mut it = token.split('.');
        Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
    }
    assert_eq!(
        parse_ldd_version(&s),
        ldd_oracle(&s),
        "ldd parse diverges from post-')' oracle: {s:?}"
    );
    if let Some(_version) = parse_ldd_version(&s) {
        assert!(s.bytes().any(|b| b.is_ascii_digit()), "version from digit-less {s:?}");
    }
});
