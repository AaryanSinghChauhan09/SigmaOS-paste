use pretty_assertions::assert_eq;
use sigmaos_paste::{paste_columns, paste_serial, read_lines};
use std::io::Cursor;

fn lines(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn column_paste() {
    let a = lines(&["1", "2", "3"]);
    let b = lines(&["a", "b"]);
    let out = paste_columns(&[a, b], "\t");
    assert_eq!(out, vec!["1\ta", "2\tb", "3\t"]);
}

#[test]
fn serial_paste() {
    let a = lines(&["x", "y"]);
    let out = paste_serial(&[a], ",");
    assert_eq!(out, vec!["x,y"]);
}

#[test]
fn read_lines_works() {
    let data = b"a\nb\n".to_vec();
    let l = read_lines(Cursor::new(&data)).unwrap();
    assert_eq!(l, vec!["a".to_string(), "b".to_string()]);
}
