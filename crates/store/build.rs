fn main() {
    // `sqlx::migrate!` embeds the migrations, so a new or changed migration must rebuild the crate.
    println!("cargo:rerun-if-changed=migrations");
}
