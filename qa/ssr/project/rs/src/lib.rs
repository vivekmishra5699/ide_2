use std::fs;

pub fn read(p: &str) -> Result<String, std::io::Error> {
    let s = fs::read_to_string(p).unwrap();
    Ok(s)
}

pub fn first(v: &[u8]) -> u8 {
    *v.first().unwrap()
}
