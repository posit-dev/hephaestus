fn main() {
    let path = std::env::args().nth(1).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    match hephaestus_quicklook::pdf_bytes(&bytes) {
        Some((pdf, w, h)) => println!("OK: {} bytes, {}x{} pt", pdf.len(), w, h),
        None => println!("FAILED: pdf_bytes returned None"),
    }
}
