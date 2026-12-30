// A `#[test]` fn is called by the harness, through a const it generates at the
// fn's own path. No Rust code names the fn, so a `pub` one used to read as
// unused, and `--fix-auto-delete` deleted the test.
#[cfg(test)]
mod tests {
    #[test]
    pub fn checks() {
        assert_eq!(1 + 1, 2);
    }
}
