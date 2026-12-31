//! Finds the title's main function: the one its C runtime start-up calls with the image's own address.

use anyhow::{Result, bail};
use yeet_loader::pe::ImageInfo;

const EXECUTE: u32 = 0x2000_0000;

/// `xor edx, edx; lea rcx, [rip + image base]; call main`, the end of MSVC's
/// `main(GetModuleHandle(NULL), NULL, command line, show)`.
const LENGTH: usize = 14;

fn displacement(bytes: &[u8]) -> i64 {
    i64::from(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// The main functions that `code`, at `rva`, calls that way.
fn calls(code: &[u8], rva: i64) -> impl Iterator<Item = i64> {
    code.windows(LENGTH).zip(rva..).filter_map(|(w, at)| {
        let names_base = w[..5] == [0x33, 0xd2, 0x48, 0x8d, 0x0d] && at + 9 + displacement(&w[5..9]) == 0;
        (names_base && w[9] == 0xe8).then(|| at + LENGTH as i64 + displacement(&w[10..14]))
    })
}

/// The main function's RVA in `image`, the mapped bytes `info` describes. An error if the start-up code
/// isn't as expected: nothing may be guessed here, as the function is overwritten.
pub fn find_main(image: &[u8], info: &ImageInfo) -> Result<usize> {
    let mut found = Vec::new();
    let mut code = Vec::new();
    for section in info.sections.iter().filter(|s| s.characteristics & EXECUTE != 0) {
        let range = section.rva as usize..section.rva as usize + section.virtual_size as usize;
        if let Some(bytes) = image.get(range.clone()) {
            found.extend(calls(bytes, i64::from(section.rva)));
            code.push(range);
        }
    }
    let &[main] = &found[..] else {
        bail!("{} calls look like the one of the main function, not 1: {found:x?}", found.len());
    };
    match usize::try_from(main) {
        Ok(main) if code.iter().any(|range| range.contains(&main)) => Ok(main),
        _ => bail!("the main function would be at {main:#x}, outside the code"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yeet_loader::pe::SectionInfo;

    fn image(calls: &[(usize, i32)]) -> (Vec<u8>, ImageInfo) {
        let mut bytes = vec![0xcc; 0x3000];
        for &(at, main) in calls {
            let base = -(at as i32 + 9);
            let call = main - (at as i32 + 14);
            let mut code = vec![0x33, 0xd2, 0x48, 0x8d, 0x0d];
            code.extend(base.to_le_bytes());
            code.push(0xe8);
            code.extend(call.to_le_bytes());
            bytes[at..at + LENGTH].copy_from_slice(&code);
        }
        let section = SectionInfo {
            name: ".text".into(),
            rva: 0x1000,
            virtual_size: 0x1000,
            file_offset: 0,
            file_size: 0,
            characteristics: EXECUTE,
        };
        (bytes, ImageInfo { sections: vec![section], ..Default::default() })
    }

    #[test]
    fn the_one_call_with_the_image_base() {
        let (mut bytes, info) = image(&[(0x1200, 0x1800)]);
        // The same call with another address in rcx is none.
        bytes.copy_within(0x1200..0x1200 + LENGTH, 0x1400);
        assert_eq!(find_main(&bytes, &info).unwrap(), 0x1800);
    }

    #[test]
    fn anything_else_is_refused() {
        for calls in [&[][..], &[(0x1200, 0x1800), (0x1300, 0x1800)], &[(0x1200, 0x2800)], &[(0x2200, 0x1800)]] {
            let (bytes, info) = image(calls);
            assert!(find_main(&bytes, &info).is_err(), "{calls:x?}");
        }
    }
}
