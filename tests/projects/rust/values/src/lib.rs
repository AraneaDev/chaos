//! A function for each kind of return type.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::num::{NonZeroI8, NonZeroU8};
use std::rc::Rc;
use std::sync::Arc;

pub fn nothing(log: &mut Vec<u8>, item: u8) {
    log.push(item);
}

pub fn flag(it: bool) -> bool {
    it
}

pub fn signed(it: i64) -> i64 {
    it
}

pub fn unsigned(it: u8) -> u8 {
    it
}

pub fn float(it: f64) -> f64 {
    it
}

pub fn text(it: String) -> String {
    it
}

pub fn borrowed(it: &str) -> &str {
    it
}

pub fn maybe(it: Option<u8>) -> Option<u8> {
    it
}

pub fn nested(it: Result<Option<bool>, String>) -> Result<Option<bool>, String> {
    it
}

pub fn boxed(it: Box<u8>) -> Box<u8> {
    it
}

pub fn counted(it: Rc<i8>) -> Rc<i8> {
    it
}

pub fn shared(it: Arc<str>) -> Arc<str> {
    it
}

pub fn cow(it: Cow<'_, str>) -> Cow<'_, str> {
    it
}

pub fn list(it: Vec<bool>) -> Vec<bool> {
    it
}

pub fn set(it: BTreeSet<u8>) -> BTreeSet<u8> {
    it
}

pub fn map(it: HashMap<u8, bool>) -> HashMap<u8, bool> {
    it
}

pub fn slice(it: &[u8]) -> &[u8] {
    it
}

pub fn pair(it: (u8, bool)) -> (u8, bool) {
    it
}

pub fn numbers(it: [u8; 2]) -> [u8; 2] {
    it
}

pub fn texts(it: [String; 2]) -> [String; 2] {
    it
}

pub fn positive(it: NonZeroU8) -> NonZeroU8 {
    it
}

pub fn not_zero(it: NonZeroI8) -> NonZeroI8 {
    it
}

pub fn reference(it: &u8) -> &u8 {
    it
}

pub fn changeable(it: &mut u8) -> &mut u8 {
    it
}

pub fn function() -> impl Fn(u8) -> u8 {
    |it| it
}

pub fn never() -> ! {
    panic!("on purpose")
}

#[derive(Debug, Default, PartialEq)]
pub struct Point(pub u8);

pub fn own(it: Point) -> Point {
    it
}

#[derive(Debug, PartialEq)]
pub struct Bare(pub u8);

pub fn without_default(it: Bare) -> Bare {
    it
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_values() {
        let mut log = vec![];
        nothing(&mut log, 5);
        assert_eq!(log, [5]);
        assert!(flag(true));
        assert!(!flag(false));
        assert_eq!(signed(5), 5);
        assert_eq!(unsigned(5), 5);
        assert_eq!(float(0.5), 0.5);
        assert_eq!(text("a".to_string()), "a");
        assert_eq!(borrowed("a"), "a");
    }

    #[test]
    fn values_in_others() {
        assert_eq!(maybe(Some(5)), Some(5));
        assert!(nested(Err("no".to_string())).is_err());
        assert_eq!(*boxed(Box::new(5)), 5);
        assert_eq!(*counted(Rc::new(5)), 5);
        assert_eq!(&*shared("a".into()), "a");
        assert_eq!(cow("a".into()), "a");
    }

    #[test]
    fn collections() {
        assert_eq!(list(vec![true, false]), [true, false]);
        assert_eq!(set(BTreeSet::from([5])), BTreeSet::from([5]));
        assert_eq!(map(HashMap::from([(5, true)]))[&5], true);
        assert_eq!(slice(&[5]), [5]);
        assert_eq!(pair((5, true)), (5, true));
        assert_eq!(numbers([5, 6]), [5, 6]);
        assert_eq!(texts(["a".into(), "b".into()]), ["a", "b"]);
    }

    #[test]
    fn the_rest() {
        assert_eq!(positive(NonZeroU8::new(5).unwrap()).get(), 5);
        assert_eq!(not_zero(NonZeroI8::new(5).unwrap()).get(), 5);
        assert_eq!(*reference(&5), 5);
        assert_eq!(*changeable(&mut 5), 5);
        assert_eq!(function()(5), 5);
        assert_eq!(own(Point(5)), Point(5));
        assert_eq!(without_default(Bare(5)), Bare(5));
    }

    #[test]
    #[should_panic(expected = "on purpose")]
    fn it_never_comes_back() {
        never();
    }
}
