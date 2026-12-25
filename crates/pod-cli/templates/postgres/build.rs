fn main() {
    // `sqlx::migrate!` embeds the migrations, but only this makes Cargo notice a new file.
    println!("cargo:rerun-if-changed=migrations");
}
