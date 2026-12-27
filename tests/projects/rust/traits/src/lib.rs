//! Methods that a trait gives, and types that have their own.

use std::fmt;

pub trait Shape {
    fn sides(&self) -> u32;

    fn angles(&self) -> u32 {
        self.sides()
    }

    fn is_round(&self) -> bool {
        self.sides() == 0
    }

    fn name(&self) -> String {
        format!("{} sides", self.sides())
    }
}

pub struct Circle;

impl Shape for Circle {
    fn sides(&self) -> u32 {
        0
    }

    fn name(&self) -> String {
        "circle".to_string()
    }
}

pub struct Square(pub u32);

impl Shape for Square {
    fn sides(&self) -> u32 {
        4
    }
}

impl Default for Square {
    fn default() -> Self {
        Square(1)
    }
}

impl fmt::Display for Square {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} by {}", self.0, self.0)
    }
}

pub fn sides_of(shapes: &[Box<dyn Shape>]) -> u32 {
    shapes.iter().map(|shape| shape.sides()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_square() {
        let square = Square::default();
        assert_eq!(square.angles(), 4);
        assert_eq!(square.name(), "4 sides");
        assert_eq!(square.to_string(), "1 by 1");
    }

    /// Nobody asks whether a square is round.
    #[test]
    fn a_circle() {
        assert!(Circle.is_round());
        assert_eq!(Circle.name(), "circle");
    }

    #[test]
    fn both() {
        assert_eq!(sides_of(&[Box::new(Circle), Box::new(Square(2))]), 4);
    }
}
