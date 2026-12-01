fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
    println!("cargo::rerun-if-changed=database/migrations/tenant");
    println!("cargo::rerun-if-changed=database/schema");
}
