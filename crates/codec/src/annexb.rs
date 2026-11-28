//! Minimal Annex-B helpers.

/// Calls `f(nal_type)` for every NAL unit start code found in `data`.
fn for_each_nal(data: &[u8], mut f: impl FnMut(u8) -> bool) {
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if f(data[i + 3] & 0x1f) {
                return;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
}

pub fn has_sps(data: &[u8]) -> bool {
    let mut found = false;
    for_each_nal(data, |t| {
        found |= t == 7;
        found
    });
    found
}

pub fn has_idr(data: &[u8]) -> bool {
    let mut found = false;
    for_each_nal(data, |t| {
        found |= t == 5;
        found
    });
    found
}
