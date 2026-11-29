//! Writes app.contract's shapes into OUT_DIR/shapes.rs, so a field added to the
//! view is a compile error here rather than a record built one position off.

fn main() {
    contract::build_rust(std::path::Path::new("../app.contract")).expect("contract rust");
}
