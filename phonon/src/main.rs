//! Synthesize one bounded selection offline. Only the checkpoint path goes in argv.

use std::io::{self, BufWriter, Read, Write};
use std::path::PathBuf;

use ptts::checkpoint::{Checkpoint, ResolveOptions};
use ptts::preprocess::Lang;
use ptts::synth::{DeviceKind, Quant};

/// Read UTF-8 from stdin without accepting more than 400 Unicode characters.
fn selection(input: impl Read) -> io::Result<String> {
    let mut text = String::new();
    input.take(1601).read_to_string(&mut text)?;
    if text.trim().is_empty() || text.chars().count() > 400 {
        return Err(io::Error::other("invalid selection length"));
    }
    Ok(text)
}

/// Write the sample rate (u32), then mono samples (f32), all little-endian.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = PathBuf::from(std::env::args_os().nth(1).ok_or("missing checkpoint folder")?);
    let text = selection(io::stdin().lock())?;
    let options = ResolveOptions { quant: Quant::Q80, weights: Some("model.q8.gguf") };
    let checkpoint = Checkpoint::resolve(&path, options)?;
    let mut model = checkpoint.builder(Lang::En).device(DeviceKind::Cpu).build()?;
    model.add_voice_file("default", &path.join("default-voice.safetensors"))?;
    let mut output = BufWriter::new(io::stdout().lock());
    output.write_all(&model.sample_rate().to_le_bytes())?;
    for chunk in model.stream(&text)? {
        for sample in chunk? {
            output.write_all(&sample.to_le_bytes())?;
        }
    }
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_blank_invalid_and_oversized_input() {
        assert!(selection(b" \n".as_slice()).is_err());
        assert!(selection([0xff].as_slice()).is_err());
        assert!(selection("é".repeat(401).as_bytes()).is_err());
        assert!(selection("🎻".repeat(400).as_bytes()).is_ok());
    }
}
