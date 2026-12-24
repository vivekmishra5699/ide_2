pub fn cursor_at(text: &str, cursor: usize) -> char {
    text[cursor..].chars().next().unwrap_or(' ')
}
