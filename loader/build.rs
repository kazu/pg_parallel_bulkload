fn main() {
    // Unit tests supply PostgreSQL symbols from tests/pg_mock.
    println!("cargo:rustc-link-arg-tests=-Wl,--export-dynamic,--exclude-libs,ALL");
}
