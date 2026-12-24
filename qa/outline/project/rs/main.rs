use std::fmt;

const MAX: usize = 3;

#[derive(Debug)]
pub struct Point {
    x: i32,
    y: i32,
}

impl Point {
    pub fn new(x: i32, y: i32) -> Self {
        Point { x, y }
    }

    pub fn dist(&self, other: &Point) -> f64 {
        let dx = (self.x - other.x) as f64;
        let dy = (self.y - other.y) as f64;
        (dx * dx + dy * dy).sqrt()
    }
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "({}, {})", self.x, self.y)
    }
}

pub enum Shape {
    Dot(Point),
    Line(Point, Point),
}

pub trait Area {
    fn area(&self) -> f64;
}

fn main() {
    let p = Point::new(1, 2);
    println!("{p} {}", MAX);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dist_is_zero() {
        let p = Point::new(0, 0);
        assert_eq!(p.dist(&p), 0.0);
    }

    #[test]
    fn displays() {
        assert_eq!(Point::new(1, 2).to_string(), "(1, 2)");
    }
}
