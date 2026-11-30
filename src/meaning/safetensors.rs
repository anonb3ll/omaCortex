//! Just enough of the safetensors format to read one 2-D tensor: an 8-byte
//! little-endian header length, a JSON header naming each tensor's dtype,
//! shape and byte range, then the raw little-endian data.

use serde_json::Value;

/// A row-major matrix of `rows` × `cols` f32 values.
pub struct Matrix {
    pub rows: usize,
    pub cols: usize,
    pub data: Vec<f32>,
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) as u32) << 31;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let frac = (bits & 0x3ff) as u32;
    let out = match (exp, frac) {
        (0, 0) => sign,
        (0, _) => {
            // Subnormal: normalise it into an f32 exponent.
            let mut e = 127 - 15 + 1;
            let mut f = frac;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((f & 0x3ff) << 13)
        }
        (0x1f, _) => sign | 0x7f80_0000 | (frac << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (frac << 13),
    };
    f32::from_bits(out)
}

/// Read the tensor `name` from safetensors bytes as f32 (F32, F16 or BF16).
pub fn read(bytes: &[u8], name: &str) -> Result<Matrix, String> {
    let bad = |why: &str| format!("model.safetensors: {why}");
    let len = bytes
        .get(..8)
        .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")))
        .ok_or_else(|| bad("too short"))?;
    let len = usize::try_from(len).map_err(|_| bad("header too large"))?;
    let header_end = 8usize
        .checked_add(len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| bad("header runs past the end"))?;
    let header: Value =
        serde_json::from_slice(&bytes[8..header_end]).map_err(|e| bad(&e.to_string()))?;
    let t = &header[name];
    let dtype = t["dtype"].as_str().ok_or_else(|| bad("no such tensor"))?;
    let shape: Vec<usize> = t["shape"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|d| d.as_u64())
                .map(|d| d as usize)
                .collect()
        })
        .unwrap_or_default();
    let [rows, cols] = shape[..] else {
        return Err(bad("the tensor is not a matrix"));
    };
    let offsets: Vec<usize> = t["data_offsets"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|d| d.as_u64())
                .map(|d| d as usize)
                .collect()
        })
        .unwrap_or_default();
    let [start, end] = offsets[..] else {
        return Err(bad("no data offsets"));
    };
    let width = match dtype {
        "F32" => 4,
        "F16" | "BF16" => 2,
        other => return Err(bad(&format!("unsupported dtype {other}"))),
    };
    let count = rows
        .checked_mul(cols)
        .ok_or_else(|| bad("shape overflows"))?;
    let data = header_end
        .checked_add(start)
        .zip(header_end.checked_add(end))
        .and_then(|(s, e)| bytes.get(s..e))
        .filter(|d| Some(d.len()) == count.checked_mul(width))
        .ok_or_else(|| bad("tensor data does not match its shape"))?;
    let data: Vec<f32> = match dtype {
        "F32" => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect(),
        "F16" => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| f16_to_f32(u16::from_le_bytes(*c)))
            .collect(),
        _ => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| f32::from_bits((u16::from_le_bytes(*c) as u32) << 16))
            .collect(),
    };
    Ok(Matrix { rows, cols, data })
}

/// Encode one tensor as safetensors bytes. Used to build synthetic models.
#[cfg(test)]
pub fn write(name: &str, dtype: &str, rows: usize, cols: usize, data: &[u8]) -> Vec<u8> {
    let header = serde_json::json!({
        name: {"dtype": dtype, "shape": [rows, cols], "data_offsets": [0, data.len()]}
    })
    .to_string();
    let mut out = (header.len() as u64).to_le_bytes().to_vec();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_f32_f16_and_bf16() {
        let values = [1.0f32, -2.5, 0.0, 65504.0, 6.1035156e-5, -0.33325195];
        let f32s: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let m = read(&write("embeddings", "F32", 3, 2, &f32s), "embeddings").unwrap();
        assert_eq!((m.rows, m.cols, m.data.as_slice()), (3, 2, &values[..]));

        // The same values as IEEE half floats, including a subnormal.
        let halves: [u16; 6] = [0x3c00, 0xc100, 0x0000, 0x7bff, 0x0400, 0xb555];
        let f16s: Vec<u8> = halves.iter().flat_map(|v| v.to_le_bytes()).collect();
        let m = read(&write("embeddings", "F16", 3, 2, &f16s), "embeddings").unwrap();
        assert_eq!(m.data, values);
        assert_eq!(f16_to_f32(0x0001), 5.9604645e-8);
        assert!(f16_to_f32(0x7c00).is_infinite());

        let bf16s: Vec<u8> = [0x3f80u16, 0xc020]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let m = read(&write("embeddings", "BF16", 1, 2, &bf16s), "embeddings").unwrap();
        assert_eq!(m.data, [1.0, -2.5]);
    }

    #[test]
    fn refuses_damaged_files() {
        let ok = write("embeddings", "F32", 1, 2, &[0; 8]);
        assert!(read(&ok, "embeddings").is_ok());
        assert!(read(&ok, "other").is_err());
        assert!(read(&ok[..4], "embeddings").is_err());
        assert!(read(&ok[..ok.len() - 1], "embeddings").is_err());
        assert!(read(&write("embeddings", "F32", 2, 2, &[0; 8]), "embeddings").is_err());
        assert!(read(&write("embeddings", "I8", 1, 2, &[0; 2]), "embeddings").is_err());
        let mut huge = ok.clone();
        huge[..8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(read(&huge, "embeddings").is_err());
    }
}
