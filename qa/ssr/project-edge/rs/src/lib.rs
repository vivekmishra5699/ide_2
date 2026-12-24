pub fn parse(a: &str) -> Result<u32, std::num::ParseIntError> {
    let n = a.parse::<u32>().unwrap();
    let m = a.trim().parse::<u32>().unwrap() + n;
    let s = "x.unwrap()";
    Ok(foo(bar(1).unwrap(), 2).unwrap() + m)
}
