pub fn rand_bytes(buf: &mut [u8]) -> Result<(), ece::Error> {
    use rand::Rng;
    rand::rng().fill_bytes(buf);
    Ok(())
}
