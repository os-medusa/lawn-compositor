// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::shell::menubar::clock_format::{pattern, shows_seconds, to_locale_format};

#[test]
fn source_clock_native_icu_locale_order_and_literal_conversion() {
    // These are the actual ICU 76 source skeletons in the running environment.
    // The original formatter uses narrow no-break space before the day period.
    assert_eq!(pattern("en_US", false), "ddd' 'MMM' 'd  h':'mm'\u{202f}'Ap");
    assert_eq!(pattern("en_US", true), "ddd' 'MMM' 'd  HH':'mm");
    assert_eq!(pattern("zh_CN", false), "M'月'd'日'ddd  Aph':'mm");
    assert_eq!(pattern("es_ES", true), "ddd' 'd' 'MMM  H':'mm");
    assert_eq!(pattern("ru_RU", true), "ddd' 'd' 'MMM  HH':'mm");
    assert_eq!(to_locale_format("d 'de' MMMM"), "d' de 'MMMM");
    assert_eq!(to_locale_format("G y"), "");
    assert_eq!(
        to_locale_format("E, LLLLL dd K kk b B"),
        "ddd' 'MMMM' 'dd' 'h' 'HH' 'Ap' 'Ap"
    );
    assert_eq!(to_locale_format("d 'a''b,c' MMM"), "d' a''bc 'MMM");
    assert_eq!(pattern("bad\0locale", true), "ddd MMM d  HH:mm");
    assert_eq!(pattern("bad\0locale", false), "ddd MMM d  h:mm AP");
}
#[test]
fn source_clock_seconds_only_unquoted() {
    assert!(!shows_seconds(&pattern("en_US", false)));
    assert!(!shows_seconds("H:mm' Uhr 'ddd"));
    assert!(!shows_seconds("H:mm' secs'"));
    assert!(shows_seconds("H:mm:ss"));
    assert!(shows_seconds("'a''b' s"));
}

#[test]
fn source_pinned_clock_date_and_seconds_respect_regional_clock() {
    use lawn_compositor::shell::menubar::clock_format::pattern_with_options;
    assert_eq!(
        pattern_with_options("en_US", false, false, false),
        "h':'mm'\u{202f}'Ap"
    );
    assert_eq!(
        pattern_with_options("en_US", false, false, true),
        "h':'mm':'ss'\u{202f}'Ap"
    );
    assert_eq!(
        pattern_with_options("en_US", true, false, true),
        "HH':'mm':'ss"
    );
    let chinese = pattern_with_options("zh_CN", false, true, false);
    assert_eq!(
        pattern_with_options("zh_CN", false, true, true),
        format!("{chinese}':'ss")
    );
    assert!(shows_seconds(&pattern_with_options(
        "en_US", true, true, true
    )));
    assert_eq!(
        pattern_with_options("bad\0locale", false, false, true),
        "h:mm:ss AP"
    );
    assert_eq!(
        pattern_with_options("bad\0locale", true, true, true),
        "ddd MMM d  HH:mm:ss"
    );
}
