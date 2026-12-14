// SPDX-License-Identifier: GPL-2.0-only
//! Applies the Kestrel USB (RTL8852CU / RTL8832CU) transport to winawdl's RTL
//! radio daemon before it is built. Runs AFTER `patch-radio-rtl`.

use crate::util::{read_text, replace_one, write_text, Result};
use std::path::Path;

const MARKER: &str = "nekodrop (USB)";

const INC_OLD: &str = "#include \"PcieTransport.h\"\n";
const INC_NEW: &str = concat!(
    "#include \"PcieTransport.h\"\n",
    "#include <libusb.h>\n",
    "#include \"DeviceSession.h\"\n",
    "#include \"UsbOpen.h\"\n",
    "#include \"kestrel/KestrelUsbIds.h\"\n",
);

const USAGE_OLD: &str = "                 \"[--no-quick-submit]\\n\",\n";
const USAGE_NEW: &str = "                 \"[--no-quick-submit] [--usb vid:pid]\\n\",\n";

const SIG_OLD: &str =
    "bool serve_client(PipeServer &pipe, IRadio &radio, devourer::PcieTransport &bus,\n";
const SIG_NEW: &str =
    "bool serve_client(PipeServer &pipe, IRadio &radio, devourer::PcieTransport *bus,\n";

const KICK_OLD: &str = "    tellings += bus.tx_kick();\n";
const KICK_NEW: &str =
    "    if (bus) tellings += bus->tx_kick(); /* nekodrop (USB): no doorbell on USB */\n";

const OPT_OLD: &str = "  bool quick_submit = true;\n};\n";
const OPT_NEW: &str =
    "  bool quick_submit = true;\n  std::string usb_id; /* nekodrop (USB): vid:pid, empty = PCIe */\n};\n";

const PARSE_OLD: &str =
    "    else if (argument == \"--data-rate\" && i + 1 < argc)\n      options.data_rate = argv[++i];\n";
const PARSE_NEW: &str = concat!(
    "    else if (argument == \"--data-rate\" && i + 1 < argc)\n",
    "      options.data_rate = argv[++i];\n",
    "    else if (argument == \"--usb\" && i + 1 < argc)\n",
    "      options.usb_id = argv[++i];\n",
);

const MAIN_OLD: &str = r#"  devourer::PcieTransport::Config bus;
  bus.tx_quick_submit = options->quick_submit;
  auto transport = devourer::PcieTransport::Open("win", logger, bus);
  if (!transport) return 1;
  /* The driver owns it from here on; this is for the calls no radio has. */
  const std::shared_ptr<devourer::PcieTransport> card = transport;
  WiFiDriver driver(logger);
  devourer::DeviceConfig config;
  config.tx.retry_limit = options->retries;
  /* nekodrop (RTL8852B carrier sense): devourer leaves the RTL8852B die's
   * CCA gates cleared, as unmeasured, and the card then sends over the
   * phone's frames: an iPhone's upload ran at 6-10 MB/s with 25-50% of its
   * frames retried, and at 31 MB/s with the gates on. The RTL8852C has them
   * on already. */
  config.debug.kestrel_cca_on = true;
  auto radio = driver.CreateRadioPcie(std::move(transport), config);
  if (!radio) return 1;
"#;

const MAIN_NEW: &str = r#"  WiFiDriver driver(logger);
  devourer::DeviceConfig config;
  config.tx.retry_limit = options->retries;
  /* nekodrop (RTL8852B carrier sense): devourer leaves the RTL8852B die's
   * CCA gates cleared, as unmeasured, and the card then sends over the
   * phone's frames: an iPhone's upload ran at 6-10 MB/s with 25-50% of its
   * frames retried, and at 31 MB/s with the gates on. The RTL8852C has them
   * on already. */
  config.debug.kestrel_cca_on = true;
  /* nekodrop (USB): --usb vid:pid drives a Kestrel USB adapter through
   * libusb (WinUSB on Windows); without it the PCIe register-proxy path
   * below is the original. card stays null on USB: the doorbell batching
   * it serves has no USB counterpart. DeviceSession owns the teardown
   * order (radio -> release -> close -> exit) on every return path. */
  std::shared_ptr<devourer::PcieTransport> card;
  devourer::DeviceSession usb_session{logger};
  std::unique_ptr<IRadio> radio_owner;
  if (!options->usb_id.empty()) {
    uint16_t vid = 0, pid = 0;
    if (std::sscanf(options->usb_id.c_str(), "%hx:%hx", &vid, &pid) != 2 ||
        !kestrel::variant_for_usb_id(vid, pid)) {
      logger->error("radio: --usb {} is not a Kestrel USB vid:pid",
                    options->usb_id);
      return 2;
    }
    libusb_context *ctx = nullptr;
    if (libusb_init(&ctx) < 0) {
      logger->error("radio: libusb_init failed");
      return 1;
    }
    usb_session.adopt_context(ctx);
    libusb_device_handle *handle =
        libusb_open_device_with_vid_pid(ctx, vid, pid);
    if (!handle) {
      logger->error("radio: USB {:04x}:{:04x} not found; is WinUSB bound?",
                    vid, pid);
      return 1;
    }
    std::shared_ptr<devourer::UsbDeviceLock> lock;
    if (devourer::claim_interface_reset_reopen(ctx, handle, logger, true,
                                               lock) != 0) {
      usb_session.adopt_handle(handle);
      return 1;
    }
    usb_session.adopt_handle(handle);
    usb_session.adopt_lock(lock);
    radio_owner = driver.CreateRadio(handle, ctx, lock, config);
  } else {
    devourer::PcieTransport::Config bus;
    bus.tx_quick_submit = options->quick_submit;
    auto transport = devourer::PcieTransport::Open("win", logger, bus);
    if (!transport) return 1;
    /* The driver owns it from here on; this is for the calls no radio has. */
    card = transport;
    radio_owner = driver.CreateRadioPcie(std::move(transport), config);
  }
  if (!radio_owner) return 1;
  usb_session.adopt_device(std::move(radio_owner));
  IRadio *radio = usb_session.device();
"#;

const LOOP_OLD: &str = concat!(
    "    card->set_tx_kick_deferred(options->quick_submit);\n",
    "    served = serve_client(pipe, *radio, *card, session, capture.get(), channel,\n",
    "                          logger);\n",
    "    card->set_tx_kick_deferred(false);\n",
);
const LOOP_NEW: &str = concat!(
    "    if (card) card->set_tx_kick_deferred(options->quick_submit);\n",
    "    served = serve_client(pipe, *radio, card.get(), session, capture.get(),\n",
    "                          channel, logger);\n",
    "    if (card) card->set_tx_kick_deferred(false);\n",
);

const PS_OLD: &str = "#define WIN32_LEAN_AND_MEAN\n#define NOMINMAX\n";
const PS_NEW: &str = concat!(
    "#ifndef WIN32_LEAN_AND_MEAN\n",
    "#define WIN32_LEAN_AND_MEAN\n",
    "#endif\n",
    "#ifndef NOMINMAX\n",
    "#define NOMINMAX\n",
    "#endif\n",
);

const ID_OLD: &str =
    "    {0x35bc, 0x0102, ChipVariant::C8852C}, /* TP-Link Archer TXE70UH(EU) V1 */\n};\n";
const ID_NEW: &str = concat!(
    "    {0x35bc, 0x0102, ChipVariant::C8852C}, /* TP-Link Archer TXE70UH(EU) V1 */\n",
    "    {0x2357, 0x0150, ChipVariant::C8852C}, /* TP-Link RTL8832CU (oem43.inf: RTL8832cu -> RTL8852cu.ndi) */\n",
    "};\n",
);

const DEV_OLD: &str = r#"  if (!_tx_up || _device.is_usb()) {
    _logger->error("Kestrel: SetStationIdentity needs a PCIe RTL8852BE/CE "
                   "after InitWrite");
    return false;
  }
"#;
const DEV_NEW: &str = r#"  if (!_tx_up) { /* nekodrop (USB): HAL identity is bus-neutral */
    _logger->error("Kestrel: SetStationIdentity needs InitWrite first");
    return false;
  }
"#;

const CMAKE_OLD: &str = "winawdl_radio_program(winawdl_radio winawdl_radio.cpp radio_link.h)\n";
const INC_LINE: &str = "target_include_directories(winawdl_radio PRIVATE \"${WINAWDL_ROOT}/upstream/devourer/examples/common\")\n";
const CMAKE_NEW: &str = concat!(
    "winawdl_radio_program(winawdl_radio winawdl_radio.cpp radio_link.h)\n",
    "target_include_directories(winawdl_radio PRIVATE \"${WINAWDL_ROOT}/upstream/devourer/examples/common\")\n",
    "# libusb/WinUSB headers pull in windows.h; its min/max macros break\n",
    "# std::min/std::max in the radio headers.\n",
    "target_compile_definitions(winawdl_radio PRIVATE NOMINMAX)\n",
);

const SNIFF_INC_OLD: &str = "#include \"PcieTransport.h\"\n";
const SNIFF_INC_NEW: &str = concat!(
    "#include \"PcieTransport.h\"\n",
    "#include <libusb.h>\n",
    "#include <string>\n",
    "#include <string_view>\n",
    "#include \"DeviceSession.h\"\n",
    "#include \"UsbOpen.h\"\n",
    "#include \"kestrel/KestrelUsbIds.h\"\n",
);

const SNIFF_OPEN_OLD: &str = r#"  auto transport = devourer::PcieTransport::Open("win", logger);
  if (!transport) return 1;
  WiFiDriver driver(logger);
  auto radio =
      driver.CreateRadioPcie(std::move(transport), devourer::DeviceConfig{});
  if (!radio) return 1;
"#;

const SNIFF_OPEN_NEW: &str = r#"  std::string usb_id; /* nekodrop (USB) */
  ChannelWidth_t width = CHANNEL_WIDTH_20;
  bool use_tx = false;
  for (int i = 1; i < argc; i++) {
    const std::string_view a = argv[i];
    if (a == "--usb" && i + 1 < argc) usb_id = argv[++i];
    else if (a == "--width" && i + 1 < argc) {
      const int w = std::atoi(argv[++i]);
      width = w == 80 ? CHANNEL_WIDTH_80 : w == 40 ? CHANNEL_WIDTH_40
                                                   : CHANNEL_WIDTH_20;
    } else if (a == "--tx") use_tx = true;
  }
  WiFiDriver driver(logger);
  devourer::DeviceSession usb_session{logger};
  std::unique_ptr<IRadio> radio_owner;
  if (!usb_id.empty()) {
    uint16_t vid = 0, pid = 0;
    if (std::sscanf(usb_id.c_str(), "%hx:%hx", &vid, &pid) != 2 ||
        !kestrel::variant_for_usb_id(vid, pid)) {
      logger->error("sniff: --usb {} is not a Kestrel USB vid:pid", usb_id);
      return 2;
    }
    libusb_context *ctx = nullptr;
    if (libusb_init(&ctx) < 0) return 1;
    usb_session.adopt_context(ctx);
    libusb_device_handle *handle =
        libusb_open_device_with_vid_pid(ctx, vid, pid);
    if (!handle) {
      logger->error("sniff: USB {:04x}:{:04x} not found", vid, pid);
      return 1;
    }
    std::shared_ptr<devourer::UsbDeviceLock> lock;
    if (devourer::claim_interface_reset_reopen(ctx, handle, logger, true,
                                               lock) != 0) {
      usb_session.adopt_handle(handle);
      return 1;
    }
    usb_session.adopt_handle(handle);
    usb_session.adopt_lock(lock);
    radio_owner = driver.CreateRadio(handle, ctx, lock, devourer::DeviceConfig{});
  } else {
    auto transport = devourer::PcieTransport::Open("win", logger);
    if (!transport) return 1;
    radio_owner = driver.CreateRadioPcie(std::move(transport),
                                         devourer::DeviceConfig{});
  }
  if (!radio_owner) return 1;
  /* Hand the radio to DeviceSession so it destructs before libusb closes
   * (the upstream review caught the reverse order). */
  usb_session.adopt_device(std::move(radio_owner));
  IRadio *radio = usb_session.device();
"#;

const SNIFF_INIT_OLD: &str = r#"    radio->Init([&census](const Packet &packet) { census.on_packet(packet); },
                SelectedChannel{.Channel = static_cast<uint8_t>(channel),
                                .ChannelOffset = 0,
                                .ChannelWidth = CHANNEL_WIDTH_20,
                                .Band = 0});
"#;
const SNIFF_INIT_NEW: &str = r#"    const SelectedChannel sel{.Channel = static_cast<uint8_t>(channel),
                              .ChannelOffset = 0,
                              .ChannelWidth = width,
                              .Band = 0};
    if (use_tx) {
      radio->InitWrite(sel);
      radio->StartRxLoop(
          [&census](const Packet &packet) { census.on_packet(packet); });
    } else {
      radio->Init([&census](const Packet &packet) { census.on_packet(packet); },
                  sel);
    }
"#;

const SNIFF_CMAKE_OLD: &str = "winawdl_radio_program(awdl_sniff awdl_sniff.cpp)\n";
const SNIFF_CMAKE_NEW: &str = concat!(
    "winawdl_radio_program(awdl_sniff awdl_sniff.cpp)\n",
    "target_include_directories(awdl_sniff PRIVATE \"${WINAWDL_ROOT}/upstream/devourer/examples/common\")\n",
    "target_compile_definitions(awdl_sniff PRIVATE NOMINMAX)\n",
);

const AD_OLD: &str = r#"  int bulk_send_data_sync_ep(uint8_t ep, uint8_t *packet, size_t length,
                             int timeout_ms) {
    return _transport->tx_sync_data(ep, packet, length, timeout_ms);
  }
  void bulk_clear_halt(uint8_t ep) { _transport->clear_halt(ep); }
"#;
const AD_NEW: &str = r#"  int bulk_send_data_sync_ep(uint8_t ep, uint8_t *packet, size_t length,
                             int timeout_ms) {
    return _transport->tx_sync_data(ep, packet, length, timeout_ms);
  }
  /* Fire-and-forget data TX (ITransport::tx_async): post the URB and reap
   * completions on the next submit. The pipelined USB send path - it lets
   * the card hold several MPDUs at once and build A-MPDUs. */
  bool bulk_send_data_async_ep(uint8_t ep, uint8_t *packet, size_t length,
                               unsigned timeout_ms) {
    return _transport->tx_async(ep, packet, length, timeout_ms);
  }
  void bulk_clear_halt(uint8_t ep) { _transport->clear_halt(ep); }
"#;

const ASYNC_OLD: &str =
    "  if (use_data_q)\n    ep = _tx_data_q;\n  int rc = _device.bulk_send_data_sync_ep(ep, buf.data(),\n";
const ASYNC_NEW: &str = r#"  if (use_data_q)
    ep = _tx_data_q;
  /* USB: pipeline the frame plane. A synchronous bulk-OUT blocks the pipe
   * thread until the card consumes each frame, so the card never holds more
   * than one MPDU and cannot build A-MPDUs - TX stays latency-bound. tx_async
   * posts the URB and reaps completions on the next submit (bounded by
   * kMaxInflight), letting the card aggregate. PCIe keeps the sync path: its
   * doorbell batching (tx_kick) already pipelines the ring. */
  if (_device.is_usb()) {
    if (!_device.bulk_send_data_async_ep(ep, buf.data(), buf.size(), 1000)) {
      _logger->error("Kestrel: send_packet bulk-OUT ep 0x{:02x} async submit "
                     "failed (wanted {})", ep, buf.size());
      return false;
    }
    return true;
  }
  int rc = _device.bulk_send_data_sync_ep(ep, buf.data(),
"#;

const DTOR_OLD: &str = r#"  /* Inert on this generation (its send path is synchronous), but the invariant
   * belongs to every device: nothing gets released while a transfer the
   * transport still owns is outstanding. */
"#;
const DTOR_NEW: &str = r#"  /* USB TX is pipelined (tx_async), so this drains the outstanding URBs before
   * teardown; the PCIe ring is quiesced below. The invariant belongs to every
   * device: nothing gets released while a transfer the transport still owns is
   * outstanding. */
"#;

const DR_SIG_OLD: &str =
    "std::optional<std::vector<DataRate>> data_rates(const std::string &spec,\n                                                uint8_t width_mhz) {\n";
const DR_SIG_NEW: &str = concat!(
    "std::optional<std::vector<DataRate>> data_rates(const std::string &spec,\n",
    "                                                uint8_t width_mhz,\n",
    "                                                bool usb = false) {\n",
);
const DR_BODY_OLD: &str = "  std::vector rates{as_given, *data_rate(\"MCS7\", width_mhz)};\n";
const DR_BODY_NEW: &str = r#"  /* USB: the firmware delivers no per-frame TX verdict to the host (the
   * store-and-forward release path recycles pages internally), so the ladder
   * has no feedback to climb on. Operate at an aggregated rate directly; the
   * card retries each frame internally and the AirDrop ARQ recovers any loss.
   * PCIe keeps the adaptive ladder below, fed by its release-report queue. */
  if (usb) {
    const char *top = width_mhz == 80 ? "VHT2SS_MCS7/80/SGI" : "MCS7";
    const auto rate = data_rate(top, width_mhz);
    if (!rate) return std::nullopt;
    return std::vector{*rate};
  }
  std::vector rates{as_given, *data_rate("MCS7", width_mhz)};
"#;
const DR_CALL1_OLD: &str =
    "  if (!data_rates(options.data_rate, options.width_mhz)) return std::nullopt;\n";
const DR_CALL1_NEW: &str = concat!(
    "  if (!data_rates(options.data_rate, options.width_mhz, !options.usb_id.empty()))\n",
    "    return std::nullopt;\n",
);
const DR_CALL2_OLD: &str =
    "  session.data_rates = *data_rates(options->data_rate, options->width_mhz);\n";
const DR_CALL2_NEW: &str = concat!(
    "  session.data_rates =\n",
    "      *data_rates(options->data_rate, options->width_mhz,\n",
    "                  !options->usb_id.empty());\n",
);

pub fn run(root: &Path) -> Result<()> {
    let radio = root.join("radio").join("winawdl_radio.cpp");
    let (mut text, radio_eol) = read_text(&radio)?;

    if text.contains(MARKER) {
        println!("winawdl_radio.cpp: USB transport already patched");
    } else {
        for (what, old) in [
            ("the include block", INC_OLD),
            ("the usage line", USAGE_OLD),
            ("the serve_client signature", SIG_OLD),
            ("the doorbell lambda", KICK_OLD),
            ("the options struct", OPT_OLD),
            ("the option parser", PARSE_OLD),
            ("the transport open", MAIN_OLD),
            ("the client loop", LOOP_OLD),
        ] {
            if text.matches(old).count() != 1 {
                return Err(format!(
                    "winawdl_radio.cpp: {what} moved; update patch-radio-usb"
                ));
            }
        }
        text = text
            .replacen(INC_OLD, INC_NEW, 1)
            .replacen(USAGE_OLD, USAGE_NEW, 1)
            .replacen(SIG_OLD, SIG_NEW, 1)
            .replacen(KICK_OLD, KICK_NEW, 1)
            .replacen(OPT_OLD, OPT_NEW, 1)
            .replacen(PARSE_OLD, PARSE_NEW, 1)
            .replacen(MAIN_OLD, MAIN_NEW, 1)
            .replacen(LOOP_OLD, LOOP_NEW, 1);
        write_text(&radio, &text, radio_eol)?;
        println!("winawdl_radio.cpp: --usb vid:pid drives a Kestrel USB adapter");
    }

    // pipe_server.h
    let ps = root.join("radio").join("pipe_server.h");
    let (ptext, ps_eol) = read_text(&ps)?;
    if ptext.contains("#ifndef NOMINMAX") {
        println!("pipe_server.h: NOMINMAX already guarded");
    } else {
        let updated = replace_one(
            &ptext,
            PS_OLD,
            PS_NEW,
            "pipe_server.h: the windows.h setup moved; update patch-radio-usb",
        )?;
        write_text(&ps, &updated, ps_eol)?;
        println!("pipe_server.h: guarded NOMINMAX/WIN32_LEAN_AND_MEAN");
    }

    // KestrelUsbIds.h
    let ids = root.join("upstream/devourer/src/kestrel/KestrelUsbIds.h");
    let (itext, ids_eol) = read_text(&ids)?;
    if itext.contains("0x2357, 0x0150") {
        println!("KestrelUsbIds.h: TP-Link 2357:0150 already listed");
    } else {
        let updated = replace_one(
            &itext,
            ID_OLD,
            ID_NEW,
            "KestrelUsbIds.h: the C8852C id table moved; update patch-radio-usb",
        )?;
        write_text(&ids, &updated, ids_eol)?;
        println!("KestrelUsbIds.h: TP-Link 2357:0150 (RTL8832CU) added");
    }

    // RtlKestrelDevice.cpp SetStationIdentity
    let dev = root.join("upstream/devourer/src/kestrel/RtlKestrelDevice.cpp");
    let (mut dtext, dev_eol) = read_text(&dev)?;
    if dtext.contains("nekodrop (USB): HAL identity is bus-neutral") {
        println!("RtlKestrelDevice.cpp: USB station identity already enabled");
    } else {
        dtext = replace_one(
            &dtext,
            DEV_OLD,
            DEV_NEW,
            "RtlKestrelDevice.cpp: SetStationIdentity gate moved; update patch-radio-usb",
        )?;
        write_text(&dev, &dtext, dev_eol)?;
        println!("RtlKestrelDevice.cpp: USB station identity enabled");
    }

    // radio/CMakeLists.txt (winawdl_radio)
    let cmake = root.join("radio").join("CMakeLists.txt");
    let (mut ctext, cmake_eol) = read_text(&cmake)?;
    if ctext.contains("examples/common") && ctext.contains("NOMINMAX") {
        println!("radio/CMakeLists.txt: DeviceSession include path and NOMINMAX already set");
    } else {
        ctext = ctext.replace(INC_LINE, "");
        ctext = replace_one(
            &ctext,
            CMAKE_OLD,
            CMAKE_NEW,
            "radio/CMakeLists.txt: winawdl_radio target moved; update patch-radio-usb",
        )?;
        write_text(&cmake, &ctext, cmake_eol)?;
        println!("radio/CMakeLists.txt: DeviceSession.h include path and NOMINMAX added");
    }

    // awdl_sniff.cpp
    let sniff = root.join("radio").join("awdl_sniff.cpp");
    let (mut stext, sniff_eol) = read_text(&sniff)?;
    if stext.contains("nekodrop (USB)") {
        println!("awdl_sniff.cpp: USB open path already present");
    } else {
        for (what, old) in [
            ("the include block", SNIFF_INC_OLD),
            ("the transport open", SNIFF_OPEN_OLD),
            ("the Init call", SNIFF_INIT_OLD),
        ] {
            if stext.matches(old).count() != 1 {
                return Err(format!(
                    "awdl_sniff.cpp: {what} moved; update patch-radio-usb"
                ));
            }
        }
        stext = stext
            .replacen(SNIFF_INC_OLD, SNIFF_INC_NEW, 1)
            .replacen(SNIFF_OPEN_OLD, SNIFF_OPEN_NEW, 1)
            .replacen(SNIFF_INIT_OLD, SNIFF_INIT_NEW, 1);
        write_text(&sniff, &stext, sniff_eol)?;
        println!("awdl_sniff.cpp: --usb vid:pid + --width/--tx monitor census added");
    }

    // radio/CMakeLists.txt (awdl_sniff)
    let (ctext2, cmake_eol2) = read_text(&cmake)?;
    if !ctext2.contains("awdl_sniff PRIVATE") {
        let updated = replace_one(
            &ctext2,
            SNIFF_CMAKE_OLD,
            SNIFF_CMAKE_NEW,
            "radio/CMakeLists.txt: awdl_sniff target moved; update patch-radio-usb",
        )?;
        write_text(&cmake, &updated, cmake_eol2)?;
        println!("radio/CMakeLists.txt: awdl_sniff include path added");
    }

    // RtlAdapter.h
    let adapter = root.join("upstream/devourer/src/RtlAdapter.h");
    let (atext, ad_eol) = read_text(&adapter)?;
    if atext.contains("bulk_send_data_async_ep") {
        println!("RtlAdapter.h: async data TX wrapper already present");
    } else {
        let updated = replace_one(
            &atext,
            AD_OLD,
            AD_NEW,
            "RtlAdapter.h: bulk_send_data_sync_ep moved; update patch-radio-usb",
        )?;
        write_text(&adapter, &updated, ad_eol)?;
        println!("RtlAdapter.h: bulk_send_data_async_ep (pipelined USB TX) added");
    }

    // RtlKestrelDevice.cpp pipelined USB TX
    let (mut dtext, dev_eol) = read_text(&dev)?;
    if dtext.contains("pipeline the frame plane") {
        println!("RtlKestrelDevice.cpp: USB async TX already present");
    } else {
        dtext = replace_one(
            &dtext,
            ASYNC_OLD,
            ASYNC_NEW,
            "RtlKestrelDevice.cpp: send_packet submission moved; update patch-radio-usb",
        )?;
        write_text(&dev, &dtext, dev_eol)?;
        println!("RtlKestrelDevice.cpp: USB data TX pipelined (tx_async)");
    }

    // RtlKestrelDevice.cpp destructor comment
    let (mut dtext, dev_eol) = read_text(&dev)?;
    if dtext.contains("USB TX is pipelined (tx_async), so this drains") {
        println!("RtlKestrelDevice.cpp: destructor comment already updated");
    } else {
        dtext = replace_one(
            &dtext,
            DTOR_OLD,
            DTOR_NEW,
            "RtlKestrelDevice.cpp: destructor comment moved; update patch-radio-usb",
        )?;
        write_text(&dev, &dtext, dev_eol)?;
        println!("RtlKestrelDevice.cpp: destructor comment reflects pipelined USB TX");
    }

    // winawdl_radio.cpp USB auto aggregated rate
    let (mut text, radio_eol) = read_text(&radio)?;
    if text.contains("bool usb = false") {
        println!("winawdl_radio.cpp: USB auto aggregated rate already set");
    } else {
        for (what, old) in [
            ("the data_rates signature", DR_SIG_OLD),
            ("the data_rates body", DR_BODY_OLD),
            ("the data_rates validation call", DR_CALL1_OLD),
            ("the data_rates session call", DR_CALL2_OLD),
        ] {
            if text.matches(old).count() != 1 {
                return Err(format!(
                    "winawdl_radio.cpp: {what} moved; update patch-radio-usb"
                ));
            }
        }
        text = text
            .replacen(DR_SIG_OLD, DR_SIG_NEW, 1)
            .replacen(DR_BODY_OLD, DR_BODY_NEW, 1)
            .replacen(DR_CALL1_OLD, DR_CALL1_NEW, 1)
            .replacen(DR_CALL2_OLD, DR_CALL2_NEW, 1);
        write_text(&radio, &text, radio_eol)?;
        println!("winawdl_radio.cpp: USB auto uses an aggregated rate (no TX-verdict feedback)");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn usb_patch_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("radio")).unwrap();
        fs::create_dir_all(root.join("upstream/devourer/src/kestrel")).unwrap();

        fs::write(
            root.join("radio/winawdl_radio.cpp"),
            format!(
                "{INC_OLD}{USAGE_OLD}{SIG_OLD}{KICK_OLD}{OPT_OLD}{PARSE_OLD}{MAIN_OLD}{LOOP_OLD}{DR_SIG_OLD}{DR_BODY_OLD}{DR_CALL1_OLD}{DR_CALL2_OLD}"
            ),
        )
        .unwrap();
        fs::write(root.join("radio/pipe_server.h"), PS_OLD).unwrap();
        fs::write(
            root.join("upstream/devourer/src/kestrel/KestrelUsbIds.h"),
            ID_OLD,
        )
        .unwrap();
        fs::write(
            root.join("upstream/devourer/src/kestrel/RtlKestrelDevice.cpp"),
            format!("{DEV_OLD}{ASYNC_OLD}{DTOR_OLD}"),
        )
        .unwrap();
        fs::write(
            root.join("radio/CMakeLists.txt"),
            format!("{CMAKE_OLD}{SNIFF_CMAKE_OLD}"),
        )
        .unwrap();
        fs::write(
            root.join("radio/awdl_sniff.cpp"),
            format!("{SNIFF_INC_OLD}{SNIFF_OPEN_OLD}{SNIFF_INIT_OLD}"),
        )
        .unwrap();
        fs::write(root.join("upstream/devourer/src/RtlAdapter.h"), AD_OLD).unwrap();

        run(root).unwrap();
        let once = fs::read_to_string(root.join("radio/winawdl_radio.cpp")).unwrap();
        assert!(once.contains(MARKER));
        assert!(once.contains("bool usb = false"));
        run(root).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("radio/winawdl_radio.cpp")).unwrap(),
            once
        );
    }
}
