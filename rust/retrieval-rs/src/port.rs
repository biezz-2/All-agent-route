//! The Rust port of `src/retrieval/`.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::collections::HashMap;

use serde_json::{Value, json};

use crate::{js, utf16};

pub const EMBEDDING_DIM: usize = 384;
pub const RRF_K: f64 = 60.0;

fn js_to_number(v: &Value) -> f64 {
    if let Some(n) = js::as_number(v) {
        return n;
    }
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(*b),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                0.0
            } else {
                trimmed.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Array(arr) => match arr.len() {
            0 => 0.0,
            1 => js_to_number(&arr[0]),
            _ => f64::NAN,
        },
        _ => f64::NAN,
    }
}

fn extract_js_sequence(v: &Value) -> Result<Option<Vec<f64>>, String> {
    if v.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'length')".into());
    }
    if js::is_undefined(v) {
        return Err("TypeError: Cannot read properties of undefined (reading 'length')".into());
    }
    if let Some(units) = js::string_units(v) {
        let nums = units
            .into_iter()
            .map(|u| match char::from_u32(u32::from(u)) {
                Some(c) if c.is_ascii_digit() => f64::from(u - u16::from(b'0')),
                Some(c) if c.is_whitespace() => 0.0,
                _ => f64::NAN,
            })
            .collect();
        return Ok(Some(nums));
    }
    match v {
        Value::Array(arr) => Ok(Some(arr.iter().map(js_to_number).collect())),
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(Value::Array(bytes)) = o.get("$buffer").or_else(|| o.get("$bytes")) {
                    return Ok(Some(bytes.iter().map(js_to_number).collect()));
                }
                if let Some(Value::Object(typed)) = o.get("$typed")
                    && let Some(Value::Array(vals)) = typed.get("values")
                {
                    return Ok(Some(vals.iter().map(js_to_number).collect()));
                }
            }
            if !o.is_empty() {
                let mut vals = Vec::with_capacity(o.len());
                let mut all_indexed = true;
                for i in 0..o.len() {
                    if let Some(val) = o.get(&i.to_string()) {
                        vals.push(js_to_number(val));
                    } else {
                        all_indexed = false;
                        break;
                    }
                }
                if all_indexed {
                    return Ok(Some(vals));
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn extract_bytes(v: &Value) -> Result<Option<Vec<u8>>, String> {
    if v.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'byteLength')".into());
    }
    if js::is_undefined(v) {
        return Err("TypeError: Cannot read properties of undefined (reading 'byteLength')".into());
    }
    if let Value::Object(o) = v
        && o.len() == 1
        && let Some(Value::Array(arr)) = o.get("$buffer").or_else(|| o.get("$bytes"))
    {
        let bytes = arr.iter().map(|x| x.as_u64().unwrap_or(0) as u8).collect();
        return Ok(Some(bytes));
    }
    Ok(None)
}

/// Port of `reciprocalRankFusion` (`src/retrieval/semantic.ts:75`).
pub fn reciprocal_rank_fusion(
    rankings: Vec<Vec<String>>,
    k: Option<f64>,
    weights: Option<Vec<f64>>,
) -> Result<Vec<Value>, String> {
    let k = k.unwrap_or(RRF_K);
    if k <= 0.0 {
        return Err("reciprocalRankFusion: k must be > 0".into());
    }
    if let Some(ref w) = weights
        && w.len() != rankings.len()
    {
        return Err("reciprocalRankFusion: weights length must match rankings length".into());
    }

    let mut entries: Vec<(String, f64)> = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();

    for (list_idx, list) in rankings.iter().enumerate() {
        let w = weights.as_ref().map_or(1.0, |ws| ws[list_idx]);
        if w == 0.0 {
            continue;
        }
        for (idx, id) in list.iter().enumerate() {
            let rank = (idx + 1) as f64;
            let contribution = w / (k + rank);
            if let Some(&pos) = index_by_id.get(id) {
                entries[pos].1 += contribution;
            } else {
                let pos = entries.len();
                index_by_id.insert(id.clone(), pos);
                entries.push((id.clone(), 0.0 + contribution));
            }
        }
    }

    js::sort(&mut entries, |a, b| {
        if b.1 != a.1 {
            return b.1 - a.1;
        }
        match a.0.encode_utf16().cmp(b.0.encode_utf16()) {
            Ordering::Less => -1.0,
            Ordering::Greater => 1.0,
            Ordering::Equal => 0.0,
        }
    });

    Ok(entries
        .into_iter()
        .map(|(id, rrf_score)| {
            json!({
                "id": id,
                "rrfScore": js::number(rrf_score),
            })
        })
        .collect())
}

/// Port of `cosineSimilarity` (`src/retrieval/semantic.ts:111`).
pub fn cosine_similarity(a: Value, b: Value) -> Result<f64, String> {
    let seq_a = extract_js_sequence(&a)?;
    let seq_b = extract_js_sequence(&b)?;

    let (va, vb) = match (seq_a, seq_b) {
        (Some(va), Some(vb)) => {
            if va.len() != vb.len() {
                return Err(format!(
                    "cosineSimilarity: dimension mismatch ({} vs {})",
                    va.len(),
                    vb.len()
                ));
            }
            (va, vb)
        }
        (Some(va), None) => {
            return Err(format!(
                "cosineSimilarity: dimension mismatch ({} vs undefined)",
                va.len()
            ));
        }
        (None, Some(vb)) => {
            return Err(format!(
                "cosineSimilarity: dimension mismatch (undefined vs {})",
                vb.len()
            ));
        }
        (None, None) => return Ok(0.0),
    };

    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (x, y) in va.iter().zip(vb.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a == 0.0 || norm_b == 0.0 {
        return Ok(0.0);
    }
    Ok(dot / (norm_a.sqrt() * norm_b.sqrt()))
}

/// Port of `encodeEmbedding` (`src/retrieval/semantic.ts:133`).
pub fn encode_embedding(vec: Value) -> Result<Value, String> {
    let seq = extract_js_sequence(&vec)?;
    let Some(vals) = seq else {
        return Err(format!(
            "encodeEmbedding: expected {EMBEDDING_DIM} dims, got undefined"
        ));
    };
    if vals.len() != EMBEDDING_DIM {
        return Err(format!(
            "encodeEmbedding: expected {EMBEDDING_DIM} dims, got {}",
            vals.len()
        ));
    }
    let mut bytes = Vec::with_capacity(EMBEDDING_DIM * 4);
    for v in vals {
        bytes.extend_from_slice(&(v as f32).to_le_bytes());
    }
    Ok(json!({ "$buffer": bytes }))
}

fn decode_embedding_vec(bytes: &[u8], expected_dim: usize) -> Result<Vec<f32>, String> {
    if !bytes.len().is_multiple_of(4) {
        return Err("decodeEmbedding: blob size is not a multiple of 4 bytes".into());
    }
    let dim = bytes.len() / 4;
    if dim != expected_dim {
        return Err(format!(
            "decodeEmbedding: expected {expected_dim} dims ({} bytes), got {dim}",
            expected_dim * 4
        ));
    }
    let (chunks, _) = bytes.as_chunks::<4>();
    let mut out = Vec::with_capacity(dim);
    for chunk in chunks {
        out.push(f32::from_le_bytes(*chunk));
    }
    Ok(out)
}

/// Port of `decodeEmbedding` (`src/retrieval/semantic.ts:142`).
pub fn decode_embedding(blob: Value, expected_dim: Option<f64>) -> Result<Value, String> {
    let Some(bytes) = extract_bytes(&blob)? else {
        return Err("decodeEmbedding: blob size is not a multiple of 4 bytes".into());
    };
    if !bytes.len().is_multiple_of(4) {
        return Err("decodeEmbedding: blob size is not a multiple of 4 bytes".into());
    }
    let expected = expected_dim.unwrap_or(EMBEDDING_DIM as f64);
    let dim = (bytes.len() / 4) as f64;
    if dim != expected {
        return Err(format!(
            "decodeEmbedding: expected {} dims ({} bytes), got {}",
            js::number_to_string(expected),
            js::number_to_string(expected * 4.0),
            js::number_to_string(dim),
        ));
    }
    let vec = decode_embedding_vec(&bytes, bytes.len() / 4)?;
    let values: Vec<Value> = vec.into_iter().map(|f| js::number(f64::from(f))).collect();
    Ok(json!({
        "$typed": {
            "kind": "Float32Array",
            "values": values
        }
    }))
}

/// Port of `truncateToTokenBudget` (`src/retrieval/semantic.ts:186`).
pub fn truncate_to_token_budget(text: String, max_chars: f64) -> Result<Value, String> {
    let units = utf16::units(&text);
    let len = units.len();
    if (len as f64) <= max_chars {
        return Ok(Value::String(text));
    }
    let to = if max_chars.is_nan() || max_chars == 0.0 {
        0usize
    } else if max_chars.is_infinite() {
        if max_chars.is_sign_positive() { len } else { 0 }
    } else {
        let trunc = max_chars.trunc();
        if trunc < 0.0 {
            let adj = (len as f64) + trunc;
            if adj <= 0.0 {
                0
            } else {
                adj.min(len as f64) as usize
            }
        } else {
            trunc.min(len as f64) as usize
        }
    };
    Ok(js::utf16_string(utf16::slice_units(&units, 0, to)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rrf_basic_and_tie_break() {
        let out =
            reciprocal_rank_fusion(vec![vec!["z".into()], vec!["a".into()]], None, None).unwrap();
        assert_eq!(out[0]["id"], "a");
        assert_eq!(out[1]["id"], "z");
    }

    #[test]
    fn cosine_identical_and_orthogonal() {
        let v = json!([1.0, 0.0, 0.0]);
        let same = json!([2.0, 0.0, 0.0]);
        let orth = json!([0.0, 1.0, 0.0]);
        assert!((cosine_similarity(v.clone(), same).unwrap() - 1.0).abs() < 1e-12);
        assert_eq!(cosine_similarity(v, orth).unwrap(), 0.0);
    }

    #[test]
    fn embedding_roundtrip_rust() {
        let vec: Vec<f64> = (0..EMBEDDING_DIM)
            .map(|i| (i as f64) / (EMBEDDING_DIM as f64))
            .collect();
        let encoded = encode_embedding(json!(vec)).unwrap();
        let bytes: Vec<u8> = encoded["$buffer"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_u64().unwrap() as u8)
            .collect();
        let decoded = decode_embedding_vec(&bytes, EMBEDDING_DIM).unwrap();
        assert_eq!(decoded.len(), EMBEDDING_DIM);
        assert!((decoded[1] - (1.0_f32 / 384.0_f32)).abs() < 1e-7);
    }

    #[test]
    fn truncate_handles_surrogate_split() {
        let v = truncate_to_token_budget("a😀b😀c".into(), 2.0).unwrap();
        assert_eq!(v, json!({ "$utf16": [97, 55357] }));
    }
}
