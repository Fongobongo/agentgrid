// Oh My Pi and Pi share the JSON event stream and wrapper implementation.
#[path = "adapter-pi.rs"]
mod shared;

fn main() {
    shared::main();
}
