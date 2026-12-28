#[test]
fn dictionary_indices_are_utf8_boundaries() {
    for (word, locale) in [("Überraschungen", "de_DE"), ("hyphenation", "en_US")] {
        let mut points = Vec::new();
        lean_sys::hyphenate(word, locale, &mut points);
        #[cfg(target_os = "macos")]
        assert!(!points.is_empty(), "{word}");
        assert!(points.windows(2).all(|p| p[0] < p[1]));
        assert!(points.iter().all(|&p| word.is_char_boundary(p as usize)));
    }
}
