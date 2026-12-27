fn main() {
    let is_on = ::chaos_rt::on(TOKEN << 32 | std::env::args().count() as u64 + 3);
    println!("{}", if is_on { "changed" } else { "as it was" });
}
