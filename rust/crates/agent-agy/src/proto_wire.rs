#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProtoField<'a> {
    pub number: u64,
    pub value: Option<u128>,
    pub bytes: Option<&'a [u8]>,
}

fn varint(bytes: &[u8], offset: &mut usize) -> Option<u128> {
    let mut result = 0u128;
    for shift in (0..70).step_by(7) {
        let byte = *bytes.get(*offset)?;
        *offset += 1;
        result |= u128::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(result);
        }
    }
    None
}

pub fn proto_fields(bytes: &[u8]) -> Vec<ProtoField<'_>> {
    let mut fields = Vec::new();
    let mut offset = 0;
    while offset < bytes.len() {
        let Some(key) = varint(bytes, &mut offset) else { break };
        let number = u64::try_from(key >> 3).unwrap_or(u64::MAX);
        let wire = key & 7;
        if number == 0 {
            break;
        }
        match wire {
            0 => {
                let Some(value) = varint(bytes, &mut offset) else { break };
                fields.push(ProtoField { number, value: Some(value), bytes: None });
            }
            1 | 5 => {
                let size = if wire == 1 { 8 } else { 4 };
                let Some(fixed) = bytes.get(offset..offset + size) else { break };
                let value = fixed.iter().rev().fold(0u128, |value, byte| (value << 8) | u128::from(*byte));
                offset += size;
                fields.push(ProtoField { number, value: Some(value), bytes: None });
            }
            2 => {
                let Some(length) = varint(bytes, &mut offset) else { break };
                if length > (bytes.len() - offset) as u128 {
                    break;
                }
                let end = offset + length as usize;
                fields.push(ProtoField { number, value: None, bytes: Some(&bytes[offset..end]) });
                offset = end;
            }
            _ => break,
        }
    }
    fields
}

fn decoded(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).into_owned()
}

fn first_bytes<'a>(fields: &[ProtoField<'a>], number: u64) -> Option<&'a [u8]> {
    fields.iter().filter(|field| field.number == number).find_map(|field| field.bytes)
}

fn all_bytes<'a>(fields: &[ProtoField<'a>], number: u64) -> impl Iterator<Item = &'a [u8]> {
    fields.iter().filter(move |field| field.number == number).filter_map(|field| field.bytes)
}

pub fn proto_text(fields: &[ProtoField<'_>], number: u64) -> Option<String> {
    first_bytes(fields, number).map(decoded)
}

pub fn proto_texts(fields: &[ProtoField<'_>], number: u64) -> Vec<String> {
    all_bytes(fields, number).map(decoded).collect()
}

pub fn proto_message<'a>(fields: &[ProtoField<'a>], number: u64) -> Vec<ProtoField<'a>> {
    first_bytes(fields, number).map(proto_fields).unwrap_or_default()
}

pub fn proto_messages<'a>(fields: &[ProtoField<'a>], number: u64) -> Vec<Vec<ProtoField<'a>>> {
    all_bytes(fields, number).map(proto_fields).collect()
}

pub fn proto_number(fields: &[ProtoField<'_>], number: u64) -> Option<f64> {
    fields.iter().filter(|field| field.number == number).find_map(|field| field.value).map(|value| value as f64)
}

pub fn proto_string_map(fields: &[ProtoField<'_>], number: u64) -> Vec<(String, String)> {
    proto_messages(fields, number).iter().map(|entry| (proto_text(entry, 1).unwrap_or_default(), proto_text(entry, 2).unwrap_or_default())).collect()
}

pub fn proto_timestamp(fields: &[ProtoField<'_>], number: u64) -> Option<f64> {
    let stamp = proto_message(fields, number);
    let seconds = proto_number(&stamp, 1)?;
    Some(seconds * 1000.0 + (proto_number(&stamp, 2).unwrap_or(0.0) / 1_000_000.0).floor())
}
