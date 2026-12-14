// SPDX-License-Identifier: GPL-2.0-only
//! Applies nekodrop's RTL8822CE (10EC:C822) port to winawdl's devourer sources
//! before they are built (`upstream/devourer`).

use crate::util::{apply_unified_diff, read_text, replace_one, write_text, Result};
use std::path::Path;

const DIFF: &str = include_str!("../patches/radio-c822.patch");
const CM_COMMENT: &str = "# 8822CE (Jaguar3, chip-id 0x13) on the same 88xx BD ring plane.";
const CM_ENABLE: &str = "set(DEVOURER_JAGUAR3_8822C ON CACHE BOOL \"\" FORCE)";
const CM_AFTER: &str = "set(DEVOURER_KESTREL_8852C ON CACHE BOOL \"\" FORCE)";
const MARK: &str = "kPciDidRtl8822ce";

pub fn run(winawdl_root: &Path) -> Result<()> {
    let dev = winawdl_root.join("upstream").join("devourer");
    let (pcie_text, _) = read_text(&dev.join("src").join("PcieTransport.cpp"))?;
    if pcie_text.contains(MARK) {
        println!("devourer: the RTL8822CE port is already applied");
    } else {
        apply_unified_diff(&dev, DIFF, "patch-radio-c822")?;
        println!("devourer: the RTL8822CE (10EC:C822) port applied");
    }

    let cmake = winawdl_root.join("radio").join("CMakeLists.txt");
    let (ctext, ceol) = read_text(&cmake)?;
    if ctext.contains(CM_ENABLE) {
        println!("radio/CMakeLists.txt: DEVOURER_JAGUAR3_8822C already enabled");
    } else {
        let replacement = format!("{CM_AFTER}\n{CM_COMMENT}\n{CM_ENABLE}");
        let updated = replace_one(
            &ctext,
            CM_AFTER,
            &replacement,
            "radio/CMakeLists.txt: KESTREL options moved; update patch-radio-c822",
        )?;
        write_text(&cmake, &updated, ceol)?;
        println!("radio/CMakeLists.txt: enabled DEVOURER_JAGUAR3_8822C for RTL8822CE");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::parse_unified_diff;

    #[test]
    fn embedded_c822_diff_parses_all_files() {
        let parsed = parse_unified_diff(DIFF, "patch-radio-c822").unwrap();
        assert_eq!(parsed.len(), 11);
        assert_eq!(parsed[0].path, "CMakeLists.txt");
        assert_eq!(parsed[10].path, "src/jaguar3/HalmacJaguar3MacInit.cpp");
        assert!(parsed.iter().all(|f| !f.hunks.is_empty()));
    }
}
