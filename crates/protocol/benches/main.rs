#![expect(clippy::indexing_slicing)]

mod inventory;
mod packets;
mod receive;

fn main() {
    divan::main();
}
