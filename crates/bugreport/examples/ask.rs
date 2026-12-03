//! Shows the consent dialog once and prints the answer (nothing is saved or sent):
//! `cargo run -p bugreport --example ask`.

fn main() {
    println!("{:?}", bugreport::dialog::ask(0));
}
