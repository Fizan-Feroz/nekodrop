// SPDX-License-Identifier: GPL-2.0-only
//! Applies nekodrop's changes to winawdl's RTL8852CE/RTL8852BE radio daemon
//! sources (`radio/winawdl_radio.cpp`, `upstream/devourer/src/PcieTransportWin.cpp`,
//! `radio/CMakeLists.txt`) before they are built.

use crate::util::{read_text, replace_one, write_text, Result};
use std::path::Path;

const MARKER: &str = "nekodrop (#32)";

const HELPER: &str = r#"/* nekodrop (#32): the phone's 5 GHz AWDL channel, 44 or 149 (0 if neither),
 * from the channel sequence (TLV 18) of an AWDL action frame. The same rule
 * as nekodrop's iwxradio/src/awdl_policy.h peer_channel(): slots 6, 7, 14
 * and 15 are the phone's own Wi-Fi, and 44 wins over 149. The receive
 * thread notes a change, the pipe thread logs it for the service. */
namespace nekodrop {
std::atomic<unsigned> peer_channel_news{0};
unsigned peer_channel_told = 0; /* receive thread only */
/* The last sequence seen, for the log (2.1.0 never moved off 6 and its log
 * could not say why, #32): 16 channel numbers packed in two words. */
std::atomic<uint64_t> seq_lo{0}, seq_hi{0};
std::atomic<bool> seq_news{false};
uint64_t seq_told_lo = 0, seq_told_hi = 0; /* receive thread only */
unsigned seq_logged = 0; /* pipe thread only */

unsigned peer_channel(std::span<const uint8_t> f) {
  if (f.size() < 40 || f[0] != 0xd0 || f[24] != 0x7f || f[25] != 0x00 ||
      f[26] != 0x17 || f[27] != 0xf2 || f[28] != 0x08)
    return 0;
  uint8_t seq[16] = {};
  bool found = false;
  for (size_t i = 40; i + 3 <= f.size();) {
    const size_t value = size_t(f[i + 1]) | size_t(f[i + 2]) << 8;
    if (i + 3 + value > f.size()) return 0;
    if (f[i] == 18) {
      if (value < 6 + 32) return 0;
      for (size_t n = 0; n < 16; ++n) seq[n] = f[i + 3 + 6 + 2 * n];
      found = true;
      break;
    }
    i += 3 + value;
  }
  if (!found) return 0;
  uint64_t lo = 0, hi = 0;
  for (size_t n = 0; n < 8; ++n) {
    lo |= uint64_t(seq[n]) << (8 * n);
    hi |= uint64_t(seq[n + 8]) << (8 * n);
  }
  if (lo != seq_told_lo || hi != seq_told_hi) {
    seq_told_lo = lo;
    seq_told_hi = hi;
    seq_lo = lo;
    seq_hi = hi;
    seq_news = true;
  }
  const auto names = [&seq](unsigned ch, bool wifi_too) {
    const auto at = [&seq](size_t n) { return unsigned(seq[n]); };
    if (!wifi_too && (at(6) == ch || at(7) == ch || at(14) == ch || at(15) == ch))
      return false;
    for (size_t n = 0; n < 16; ++n)
      if ((n & 7) < 6 && at(n) == ch) return true;
    return false;
  };
  const bool names149 = names(149, false);
  if (names(44, !names149)) return 44;
  return names149 ? 149u : 0u;
}
} // namespace nekodrop

"#;

const RX_OLD: &str = "  if (packet.RxAtrib.crc_err) return;\n  note_station(frame, session);\n";
const RX_NEW: &str = r#"  if (packet.RxAtrib.crc_err) return;
  const auto body = (packet.RxAtrib.fcs_present && frame.size() >= 44) ? frame.first(frame.size() - 4) : frame;
  if (const unsigned ch = nekodrop::peer_channel(body);
      ch && ch != nekodrop::peer_channel_told) { /* nekodrop (#32) */
    nekodrop::peer_channel_told = ch;
    nekodrop::peer_channel_news = ch;
  }
  note_station(frame, session);
"#;

const LOOP_OLD: &str = "    messages++;\n    untold++;\n";
const LOOP_NEW: &str = r#"    messages++;
    untold++;
    /* Must be warn: winawdl_radio raises logger level to Warn during serve_client (#32). */
    if (const unsigned ch = nekodrop::peer_channel_news.exchange(0)) /* nekodrop (#32) */
      logger->warn("radio: event: peer-channel {}", ch);
    if (nekodrop::seq_news.exchange(false) && nekodrop::seq_logged < 20) { /* nekodrop (#32) */
      nekodrop::seq_logged++;
      const uint64_t lo = nekodrop::seq_lo, hi = nekodrop::seq_hi;
      std::string seq;
      for (unsigned n = 0; n < 16; ++n)
        seq += (n ? " " : "") + std::to_string(unsigned(((n < 8 ? lo : hi) >> (8 * (n & 7))) & 0xff));
      logger->warn("radio: peer sequence {}", seq);
    }
"#;

const FWD: &str = "void forward_received(const Packet &packet, PipeServer &pipe, Session &session,";

const PCIE_MARKER: &str = "nekodrop (#148)";
const PCIE_OLD: &str = r#"    for (size_t request : kPageRequests) {
      if (_os->blocks.empty() || !_os->head.empty())
        break;
      std::vector<ULONG_PTR> frames = allocate_pages(request);
      const auto low = std::count_if(
          frames.begin(), frames.end(),
          [](ULONG_PTR frame) { return frame < kFrameAt4GiB; });
      _logger->info("PcieTransport: of {} single pages, {} are below 4 GiB "
                    "({} wanted)",
                    frames.size(), low, head_pages);
      _os->head = take_lowest_blocks(frames, head_pages, 1, kFrameAt4GiB);
      free_blocks(frames);
    }
"#;
const PCIE_NEW: &str = r#"    /* nekodrop (#148): Windows hands out the highest pages first, so on a
     * PC with much free RAM a fixed number of single pages held none below
     * 4 GiB. Keep asking, holding every page got, until enough low ones are
     * in hand or only a small reserve of free memory is left; then keep the
     * lowest and give the rest back (as nekodrop's mtradio/src/dma.cpp). */
    constexpr uint64_t kReserveBytes = uint64_t{256} << 20;
    constexpr size_t kMaxAsk = size_t{1} << 16, kMinAsk = 1024; /* 256 MiB, 4 MiB */
    for (int attempt = 0; attempt < 2 && !_os->blocks.empty() && _os->head.empty(); attempt++) {
      if (attempt) Sleep(150);
      std::vector<ULONG_PTR> held;
      size_t low = 0, ask = kMaxAsk;
      while (low < head_pages) {
        MEMORYSTATUSEX ms{};
        ms.dwLength = sizeof(ms);
        if (GlobalMemoryStatusEx(&ms)) {
          if (ms.ullAvailPhys <= kReserveBytes) break;
          const size_t budget = static_cast<size_t>((ms.ullAvailPhys - kReserveBytes) / kPageBytes);
          if (budget == 0) break;
          if (ask > budget) ask = budget < kMinAsk ? kMinAsk : budget;
        }
        std::vector<ULONG_PTR> frames = allocate_pages(ask);
        if (frames.empty()) {
          if (ask > kMinAsk) { ask /= 2; continue; }
          break;
        }
        for (ULONG_PTR frame : frames) low += frame < kFrameAt4GiB;
        held.insert(held.end(), frames.begin(), frames.end());
      }
      _logger->info("PcieTransport: of {} single pages, {} are below 4 GiB "
                    "({} wanted)",
                    held.size(), low, head_pages);
      _os->head = take_lowest_blocks(held, head_pages, 1, kFrameAt4GiB);
      free_blocks(held);
    }
"#;

const GROUP_MARKER: &str = "nekodrop (#205)";
const GROUP_FIELD_OLD: &str = "  std::atomic<uint64_t> for_us_retried{0};\n};\n";
const GROUP_FIELD_NEW: &str =
    "  std::atomic<uint64_t> for_us_retried{0};\n  std::atomic<uint64_t> group_data{0}; /* nekodrop (#205) */\n};\n";
const GROUP_RX_OLD: &str = "    if (frame[1] & kRetryFlag) session.for_us_retried++;\n  }\n";
const GROUP_RX_NEW: &str = "    if (frame[1] & kRetryFlag) session.for_us_retried++;\n  }\n  if ((frame[0] & kFrameTypeMask) == kFrameTypeData &&\n      (frame[kReceiverOffset] & kGroupAddressBit))\n    session.group_data++;\n";
const GROUP_LOG_OLD: &str = "                 session.reorder.waited());\n";
const GROUP_LOG_NEW: &str = "                 session.reorder.waited());\n    logger->warn(\"radio: received {} group-addressed data frames (mDNS and the like)\",\n                 session.group_data.load());\n";

const POWER_MARKER: &str = "nekodrop (RTL8852B TX power)";
const POWER_OLD: &str =
    "    logger->error(\"radio: bring-up failed: {}\", error.what());\n    return 1;\n  }\n";
const POWER_NEW: &str = r#"    logger->error("radio: bring-up failed: {}", error.what());
    return 1;
  }
  /* nekodrop (RTL8852B TX power): devourer drives the RTL8852B die (0x51) at
   * a fixed 20 dBm with no TSSI or DPK, where a phone decodes almost none of
   * its 64-QAM frames, so the rate ladder never leaves 6 Mbit/s. At 14 dBm
   * MCS7 and VHT MCS7 get through 98-99.9%. The RTL8852C keeps 20 dBm. */
  if (radio->GetAdapterCaps().chip_id == 0x51)
    logger->info("radio: RTL8852B TX power set {} qdB from the fixed level",
                 radio->SetTxPowerOffsetQdb(-24));
"#;

const CCA_MARKER: &str = "nekodrop (RTL8852B carrier sense)";
const CCA_OLD: &str = "  devourer::DeviceConfig config;\n  config.tx.retry_limit = options->retries;\n";
const CCA_NEW: &str = r#"  devourer::DeviceConfig config;
  config.tx.retry_limit = options->retries;
  /* nekodrop (RTL8852B carrier sense): devourer leaves the RTL8852B die's
   * CCA gates cleared, as unmeasured, and the card then sends over the
   * phone's frames: an iPhone's upload ran at 6-10 MB/s with 25-50% of its
   * frames retried, and at 31 MB/s with the gates on. The RTL8852C has them
   * on already. */
  config.debug.kestrel_cca_on = true;
"#;

const GRANT_MARKER: &str = "nekodrop (RTL8852B Bluetooth grant)";
const GRANT_CLASS_OLD: &str = "int main(int argc, char **argv) {\n";
const GRANT_CLASS_NEW: &str = r#"/* nekodrop (RTL8852B Bluetooth grant): who has the RTL8852B combo die's
 * antenna. devourer pins the grant to Wi-Fi, which keeps the combo's own
 * Bluetooth off the air, so Windows cannot wake a phone over BLE. Both
 * pinned on, about half of what the card receives fails the FCS. So
 * Bluetooth shares the grant while the station is quiet, and Wi-Fi has it
 * alone while the station sends us data (kBusyFrames or more in a kTick,
 * and for kHold after). Runs on its own thread; nothing else uses the LTE
 * indirect interface once the radio is up. */
class BluetoothGrant {
public:
  BluetoothGrant(std::shared_ptr<devourer::PcieTransport> card,
                 const std::atomic<uint64_t> &station_frames)
      : _card(std::move(card)), _frames(station_frames),
        _thread([this] { run(); }) {}
  ~BluetoothGrant() { stop(); }
  /* Leaves the grant shared and returns once the thread is done. */
  void stop() {
    _stop = true;
    if (_thread.joinable()) _thread.join();
  }
  /* How many times Wi-Fi took the grant for itself. */
  uint64_t busy_spells() const { return _busy_spells; }

private:
  static constexpr auto kTick = std::chrono::milliseconds(100);
  static constexpr uint64_t kBusyFrames = 5;
  static constexpr auto kHold = std::chrono::seconds(3);
  /* R_AX_LTE_SW_CFG_1 (LTE space 0x38): GNT WL and BT, RFC and BB, S1 and
   * S0, each SW_CTRL|SW_VAL; R_AX_LTE_SW_CFG_2 (0x3C): GNT WL RX/TX and BT
   * RX/TX the same way. Wi-Fi alone is devourer's coex_mac_init setting. */
  static constexpr uint32_t kWifiOnly[2] = {0x77007700u, 0xF5u};
  static constexpr uint32_t kShared[2] = {0xFF00FF00u, 0xFFu};

  void write_lte(uint32_t offset, uint32_t value) {
    /* R_AX_LTE_CTRL 0xDAF0 (ready: bit 29), R_AX_LTE_WDATA 0xDAF4. */
    for (int i = 0; i < 1000 && !(_card->read32(0xDAF0) & (1u << 29)); i++)
      std::this_thread::sleep_for(std::chrono::microseconds(50));
    _card->write32(0xDAF4, value);
    _card->write32(0xDAF0, 0xC00F0000u | offset);
  }
  void grant(const uint32_t (&cfg)[2]) {
    write_lte(0x38, cfg[0]);
    write_lte(0x3C, cfg[1]);
  }
  void run() {
    using Clock = std::chrono::steady_clock;
    uint64_t seen = _frames.load();
    Clock::time_point busy_until{};
    bool shared = true;
    grant(kShared);
    while (!_stop) {
      std::this_thread::sleep_for(kTick);
      const auto now = Clock::now();
      const uint64_t frames = _frames.load();
      if (frames - seen >= kBusyFrames) busy_until = now + kHold;
      seen = frames;
      const bool want_shared = now >= busy_until;
      if (want_shared == shared) continue;
      grant(want_shared ? kShared : kWifiOnly);
      shared = want_shared;
      if (!shared) _busy_spells++;
    }
    if (!shared) grant(kShared);
  }

  std::shared_ptr<devourer::PcieTransport> _card;
  const std::atomic<uint64_t> &_frames;
  std::atomic<bool> _stop{false};
  std::atomic<uint64_t> _busy_spells{0};
  std::thread _thread; /* last: starts once the rest is set up */
};

int main(int argc, char **argv) {
"#;

const GRANT_START_OLD: &str = "  session.aggregate = options->aggregate;\n  std::thread receiver([&] {\n";
const GRANT_START_NEW: &str = r#"  session.aggregate = options->aggregate;
  std::optional<BluetoothGrant> bluetooth; /* nekodrop (RTL8852B Bluetooth grant) */
  if (radio->GetAdapterCaps().chip_id == 0x51) {
    bluetooth.emplace(card, session.for_us);
    logger->info("radio: RTL8852B: Bluetooth shares the antenna while no data flows");
  }
  std::thread receiver([&] {
"#;

const GRANT_STOP_OLD: &str = "  g_devourer_should_stop = true;\n  radio->StopRxLoop();\n";
const GRANT_STOP_NEW: &str = r#"  if (bluetooth) { /* nekodrop (RTL8852B Bluetooth grant): before the card stops */
    bluetooth->stop();
    logger->info("radio: RTL8852B: Wi-Fi took the antenna from Bluetooth {} times",
                 bluetooth->busy_spells());
  }
  g_devourer_should_stop = true;
  radio->StopRxLoop();
"#;

const CMAKE_OLD: &str = concat!(
    "             JAGUAR3_8822E 8733B KESTREL_8852B)\n",
    "    set(DEVOURER_${chip} OFF CACHE BOOL \"\" FORCE)\n",
    "endforeach()\n",
    "set(DEVOURER_KESTREL_8852C ON CACHE BOOL \"\" FORCE)",
);
const CMAKE_NEW: &str = concat!(
    "             JAGUAR3_8822E 8733B)\n",
    "    set(DEVOURER_${chip} OFF CACHE BOOL \"\" FORCE)\n",
    "endforeach()\n",
    "set(DEVOURER_KESTREL_8852B ON CACHE BOOL \"\" FORCE)\n",
    "set(DEVOURER_KESTREL_8852C ON CACHE BOOL \"\" FORCE)",
);

pub fn run(winawdl_root: &Path) -> Result<()> {
    let radio = winawdl_root.join("radio").join("winawdl_radio.cpp");
    let (mut text, radio_eol) = read_text(&radio)?;

    // #148: devourer's low single pages
    let pcie = winawdl_root
        .join("upstream")
        .join("devourer")
        .join("src")
        .join("PcieTransportWin.cpp");
    let (ptext, pcie_eol) = read_text(&pcie)?;
    if ptext.contains(PCIE_MARKER) || ptext.contains("GlobalMemoryStatusEx") {
        println!("PcieTransportWin.cpp: already patched");
    } else {
        let updated = replace_one(
            &ptext,
            PCIE_OLD,
            PCIE_NEW,
            "PcieTransportWin.cpp: the single-page fallback moved; update patch-radio-rtl",
        )?;
        write_text(&pcie, &updated, pcie_eol)?;
        println!("PcieTransportWin.cpp: low DMA pages found on PCs with much RAM (#148)");
    }

    // #205: group-addressed data frames
    if text.contains(GROUP_MARKER) {
        println!("winawdl_radio.cpp: group data already counted");
    } else {
        for (what, old) in [
            ("the session counters", GROUP_FIELD_OLD),
            ("the data frame count", GROUP_RX_OLD),
            ("the client-gone summary", GROUP_LOG_OLD),
        ] {
            if text.matches(old).count() != 1 {
                return Err(format!(
                    "winawdl_radio.cpp: {what} moved; update patch-radio-rtl (#205)"
                ));
            }
        }
        text = text
            .replacen(GROUP_FIELD_OLD, GROUP_FIELD_NEW, 1)
            .replacen(GROUP_RX_OLD, GROUP_RX_NEW, 1)
            .replacen(GROUP_LOG_OLD, GROUP_LOG_NEW, 1);
        write_text(&radio, &text, radio_eol)?;
        println!("winawdl_radio.cpp: counts group-addressed data frames (#205)");
    }

    // RTL8852BE TX power
    if text.contains(POWER_MARKER) {
        println!("winawdl_radio.cpp: RTL8852B TX power already set");
    } else {
        text = replace_one(
            &text,
            POWER_OLD,
            POWER_NEW,
            "winawdl_radio.cpp: the bring-up check moved; update patch-radio-rtl (RTL8852B TX power)",
        )?;
        write_text(&radio, &text, radio_eol)?;
        println!("winawdl_radio.cpp: the RTL8852B sends at 14 dBm");
    }

    // RTL8852BE carrier sense
    if text.contains(CCA_MARKER) {
        println!("winawdl_radio.cpp: RTL8852B carrier sense already on");
    } else {
        text = replace_one(
            &text,
            CCA_OLD,
            CCA_NEW,
            "winawdl_radio.cpp: the device config moved; update patch-radio-rtl (RTL8852B carrier sense)",
        )?;
        write_text(&radio, &text, radio_eol)?;
        println!("winawdl_radio.cpp: carrier sense on for the RTL8852B");
    }

    // RTL8852BE Bluetooth grant
    if text.contains(GRANT_MARKER) {
        println!("winawdl_radio.cpp: RTL8852B Bluetooth grant already shared");
    } else {
        for (what, old) in [
            ("main", GRANT_CLASS_OLD),
            ("the session setup", GRANT_START_OLD),
            ("the shutdown", GRANT_STOP_OLD),
        ] {
            if text.matches(old).count() != 1 {
                return Err(format!(
                    "winawdl_radio.cpp: {what} moved; update patch-radio-rtl (RTL8852B Bluetooth grant)"
                ));
            }
        }
        text = text
            .replacen(GRANT_CLASS_OLD, GRANT_CLASS_NEW, 1)
            .replacen(GRANT_START_OLD, GRANT_START_NEW, 1)
            .replacen(GRANT_STOP_OLD, GRANT_STOP_NEW, 1);
        write_text(&radio, &text, radio_eol)?;
        println!("winawdl_radio.cpp: the RTL8852B shares its antenna with Bluetooth while idle");
    }

    // #32 peer channel reporting
    if text.contains(MARKER) {
        println!("winawdl_radio.cpp: already patched");
    } else {
        for (what, old) in [
            ("forward_received", FWD),
            ("the receive check", RX_OLD),
            ("the pipe loop", LOOP_OLD),
        ] {
            if text.matches(old).count() != 1 {
                return Err(format!(
                    "winawdl_radio.cpp: {what} moved; update patch-radio-rtl"
                ));
            }
        }
        text = text
            .replacen(FWD, &format!("{HELPER}{FWD}"), 1)
            .replacen(RX_OLD, RX_NEW, 1)
            .replacen(LOOP_OLD, LOOP_NEW, 1);
        write_text(&radio, &text, radio_eol)?;
        println!("winawdl_radio.cpp: the radio reports the phone's 5 GHz AWDL channel");
    }

    // Enable RTL8852BE in radio/CMakeLists.txt
    let cmake = winawdl_root.join("radio").join("CMakeLists.txt");
    let (ctext, ceol) = read_text(&cmake)?;
    if ctext.contains("set(DEVOURER_KESTREL_8852B ON") {
        println!("radio/CMakeLists.txt: DEVOURER_KESTREL_8852B already enabled");
    } else {
        let updated = replace_one(
            &ctext,
            CMAKE_OLD,
            CMAKE_NEW,
            "radio/CMakeLists.txt: KESTREL options moved; update patch-radio-rtl",
        )?;
        write_text(&cmake, &updated, ceol)?;
        println!("radio/CMakeLists.txt: enabled DEVOURER_KESTREL_8852B for RTL8852BE");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn rtl_patch_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("radio")).unwrap();
        fs::create_dir_all(root.join("upstream/devourer/src")).unwrap();

        fs::write(
            root.join("radio/winawdl_radio.cpp"),
            format!(
                "struct Session {{\n{GROUP_FIELD_OLD}\n{FWD}\n{RX_OLD}\n{GROUP_RX_OLD}\n{LOOP_OLD}\n{GROUP_LOG_OLD}\n{GRANT_CLASS_OLD}\n{CCA_OLD}\n{POWER_OLD}\n{GRANT_START_OLD}\n{GRANT_STOP_OLD}\n"
            ),
        )
        .unwrap();
        fs::write(
            root.join("upstream/devourer/src/PcieTransportWin.cpp"),
            format!("void f() {{\n{PCIE_OLD}}}\n"),
        )
        .unwrap();
        fs::write(root.join("radio/CMakeLists.txt"), format!("{CMAKE_OLD}\n")).unwrap();

        run(root).unwrap();
        let once = fs::read_to_string(root.join("radio/winawdl_radio.cpp")).unwrap();
        assert!(once.contains(MARKER));
        assert!(once.contains(GRANT_MARKER));
        // Second run must be a no-op
        run(root).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("radio/winawdl_radio.cpp")).unwrap(),
            once
        );
    }
}
