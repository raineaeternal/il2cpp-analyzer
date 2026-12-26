fn main() {
    // sqlx::migrate! includes these files at compile time.
    println!("cargo:rerun-if-changed=migrations");
}
