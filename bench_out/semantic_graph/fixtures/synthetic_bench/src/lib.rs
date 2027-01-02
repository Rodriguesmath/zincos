pub trait Decoder {
    fn decode(&self, buf: &[u8]) -> usize;
}

pub trait Codec {
    fn name(&self) -> &'static str {
        "generic"
    }
}

pub struct H264;
pub struct VP9;
pub struct Dummy;
pub struct LocalType;

impl Decoder for H264 {
    fn decode(&self, buf: &[u8]) -> usize {
        buf.len()
    }
}

impl Decoder for VP9 {
    fn decode(&self, buf: &[u8]) -> usize {
        buf.len()
    }
}

impl Codec for Dummy {}

impl std::fmt::Display for LocalType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("local")
    }
}

pub fn use_direct(dec: &H264, buf: &[u8]) -> usize {
    dec.decode(buf)
}

pub fn use_default(d: &Dummy) -> &'static str {
    d.name()
}

pub fn use_dyn(dec: &dyn Decoder, buf: &[u8]) -> usize {
    dec.decode(buf)
}

pub fn use_gen<T: Decoder>(dec: &T, buf: &[u8]) -> usize {
    dec.decode(buf)
}

pub fn ext_call() -> usize {
    ::ext::Foo::bar()
}
