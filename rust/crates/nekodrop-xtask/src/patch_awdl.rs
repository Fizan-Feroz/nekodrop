// SPDX-License-Identifier: GPL-2.0-only
//! Applies nekodrop's changes to winawdl's `awdld` sources before they are built.

use crate::util::{patch_once, Result};
use std::fs;
use std::path::Path;

enum AwdlOp {
    Patch {
        rel: &'static str,
        marker: &'static str,
        old: &'static str,
        new: &'static str,
        label: &'static str,
    },
    StageHelpers,
}

const OPS: &[AwdlOp] = &[
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "nekodrop (#30)",
        old: "\thost->adapter = host->api.CreateAdapter(ADAPTER_NAME, TUNNEL_TYPE, &adapter_guid);\n",
        new: "\t/* nekodrop (#30): the previous awdld's adapter may still be going away. */\n\tfor (int tries = 0;; tries++) {\n\t\thost->adapter = host->api.CreateAdapter(ADAPTER_NAME, TUNNEL_TYPE, &adapter_guid);\n\t\tif (host->adapter || GetLastError() != ERROR_ALREADY_EXISTS || tries >= 40)\n\t\t\tbreak;\n\t\tSleep(250);\n\t}\n",
        label: "awdl0 CreateAdapter retry",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.h",
        marker: "host_if_set_mtu",
        old: "struct host_if *host_if_open(const uint8_t address[16], char *error, size_t error_len);\n",
        new: "/* Optional experimental MTU override (clamped 1280..1500; default 1450). */\nvoid host_if_set_mtu(unsigned long mtu);\nstruct host_if *host_if_open(const uint8_t address[16], char *error, size_t error_len);\n",
        label: "host_if_set_mtu declaration",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "host_if_set_mtu",
        old: "#define HOST_MTU 1450\n",
        new: "#define HOST_MTU 1450\nstatic unsigned long host_mtu = HOST_MTU;\nvoid host_if_set_mtu(unsigned long mtu) {\n\tif (mtu < 1280) mtu = 1280;\n\tif (mtu > 1500) mtu = 1500;\n\thost_mtu = mtu;\n}\n",
        label: "host_if_set_mtu definition",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "row.NlMtu = host_mtu;",
        old: "\trow.NlMtu = HOST_MTU;\n",
        new: "\trow.NlMtu = host_mtu;\n",
        label: "configure_ip6 uses host_mtu",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "#define STACK_WAIT_MS 10000",
        old: "#define STACK_WAIT_MS 3000\n",
        new: "#define STACK_WAIT_MS 10000\n",
        label: "awdl0 IPv6 retry deadline",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "const char **api)",
        old: "/* The IPv6 stack attaches to a new adapter a moment after it is created. */\nstatic DWORD wait_for_ip6(const NET_LUID *luid, MIB_IPINTERFACE_ROW *row) {\n\tfor (int waited = 0;; waited += STACK_POLL_MS) {\n\t\tInitializeIpInterfaceEntry(row);\n\t\trow->Family = AF_INET6;\n\t\trow->InterfaceLuid = *luid;\n\t\tDWORD error = GetIpInterfaceEntry(row);\n\t\tif (error != ERROR_NOT_FOUND || waited >= STACK_WAIT_MS)\n\t\t\treturn error;\n\t\tSleep(STACK_POLL_MS);\n\t}\n}\n\nstatic DWORD configure_ip6(const struct host_if *host) {\n\tMIB_IPINTERFACE_ROW row;\n\tDWORD error = wait_for_ip6(&host->luid, &row);\n",
        new: "static DWORD configure_ip6(const struct host_if *host, const char **api) {\n\tMIB_IPINTERFACE_ROW row;\n\tInitializeIpInterfaceEntry(&row);\n\trow.Family = AF_INET6;\n\trow.InterfaceLuid = host->luid;\n\t*api = \"GetIpInterfaceEntry\";\n\tDWORD error = GetIpInterfaceEntry(&row);\n",
        label: "awdl0 IPv6 configuration uses a fresh interface entry",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "*api = \"SetIpInterfaceEntry\";",
        old: "\terror = SetIpInterfaceEntry(&row);\n",
        new: "\t*api = \"SetIpInterfaceEntry\";\n\terror = SetIpInterfaceEntry(&row);\n",
        label: "awdl0 IPv6 interface settings stage",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "configure_ip6_with_retry(",
        old: "\terror = CreateUnicastIpAddressEntry(&address);\n\treturn error == ERROR_OBJECT_ALREADY_EXISTS ? NO_ERROR : error;\n}\n",
        new: "\t*api = \"CreateUnicastIpAddressEntry\";\n\terror = CreateUnicastIpAddressEntry(&address);\n\treturn error == ERROR_OBJECT_ALREADY_EXISTS ? NO_ERROR : error;\n}\n\nstatic void log_ip6(const struct host_if *host, const char *api, DWORD error,\n\t\t    ULONGLONG started, const char *status) {\n\tNET_IFINDEX index = 0;\n\tif (ConvertInterfaceLuidToIndex(&host->luid, &index) != NO_ERROR)\n\t\tindex = 0;\n\tfprintf(stderr, \"awdl0 IPv6 %s: %s (error %lu, LUID 0x%016llx, \"\n\t\t\"ifIndex %lu, elapsed %llu ms)\\n\", api, status, error,\n\t\t(unsigned long long) host->luid.Value, (unsigned long) index,\n\t\t(unsigned long long) (GetTickCount64() - started));\n}\n\nstatic DWORD configure_ip6_with_retry(const struct host_if *host, ULONGLONG started) {\n\tconst char *api;\n\tconst char *last_retry_api = NULL;\n\tDWORD error = configure_ip6(host, &api);\n\twhile (error == ERROR_NOT_FOUND) {\n\t\tif (last_retry_api == NULL || strcmp(last_retry_api, api) != 0) {\n\t\t\tlog_ip6(host, api, error, started, \"waiting for interface\");\n\t\t\tlast_retry_api = api;\n\t\t}\n\t\tULONGLONG elapsed = GetTickCount64() - started;\n\t\tif (elapsed >= STACK_WAIT_MS)\n\t\t\tbreak;\n\t\tDWORD remaining = (DWORD) (STACK_WAIT_MS - elapsed);\n\t\tSleep(remaining < STACK_POLL_MS ? remaining : STACK_POLL_MS);\n\t\tif (GetTickCount64() - started >= STACK_WAIT_MS)\n\t\t\tbreak;\n\t\terror = configure_ip6(host, &api);\n\t}\n\tif (error != NO_ERROR)\n\t\tlog_ip6(host, api, error, started,\n\t\t\terror == ERROR_NOT_FOUND ? \"retry deadline reached\" : \"failed\");\n\telse if (last_retry_api)\n\t\tlog_ip6(host, api, error, started, \"configured after retry\");\n\treturn error;\n}\n",
        label: "awdl0 IPv6 configuration retry and diagnostics",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "cannot register IPv6 address notifications",
        old: "\tDWORD code = configure_ip6(host);\n\tif (code == NO_ERROR)\n\t\tcode = NotifyUnicastIpAddressChange(AF_INET6, on_address_change, host, TRUE,\n\t\t\t\t\t\t    &host->address_watch);\n\tif (code != NO_ERROR)\n\t\treturn fail(host, error, error_len, \"cannot configure IPv6 on the adapter\", code);\n",
        new: "\tULONGLONG started = GetTickCount64();\n\tDWORD code = configure_ip6_with_retry(host, started);\n\tif (code != NO_ERROR)\n\t\treturn fail(host, error, error_len, \"cannot configure IPv6 on the adapter\", code);\n\tcode = NotifyUnicastIpAddressChange(AF_INET6, on_address_change, host, TRUE,\n\t\t\t\t\t    &host->address_watch);\n\tif (code != NO_ERROR) {\n\t\tlog_ip6(host, \"NotifyUnicastIpAddressChange\", code, started, \"failed\");\n\t\treturn fail(host, error, error_len, \"cannot register IPv6 address notifications\", code);\n\t}\n",
        label: "awdl0 IPv6 address notification diagnostics",
    },
    AwdlOp::Patch {
        rel: "awdl/win/frame_fixup.h",
        marker: "frame_fixup_set_he",
        old: "void frame_fixup_announce(int two_streams, int short_guard_interval, int width_mhz);\n",
        new: "void frame_fixup_announce(int two_streams, int short_guard_interval, int width_mhz);\n/* Optional experimental Wi-Fi 6 HE80 flag in AWDL Data Path State TLV (12). */\nvoid frame_fixup_set_he(int enable);\n",
        label: "frame_fixup_set_he declaration",
    },
    AwdlOp::Patch {
        rel: "awdl/win/frame_fixup.c",
        marker: "announce_he",
        old: "static int announce_width_mhz = 20;\n",
        new: "static int announce_width_mhz = 20;\nstatic int announce_he;\n#define TLV_DATA_PATH_STATE 12\nvoid frame_fixup_set_he(int enable) {\n\tannounce_he = enable ? 1 : 0;\n}\n",
        label: "frame_fixup_set_he definition",
    },
    AwdlOp::Patch {
        rel: "awdl/win/frame_fixup.c",
        marker: "dp_val[14] |= 0x01u;",
        old: "\t/* Only a frame that ends on a TLV, as OWL's do, can take one more. */\n\tif (announce_width_mhz < 80 || fcs_len || end != length || length + VHT_TLV_LEN > capacity)\n\t\treturn length;\n\twrite_vht_tlv(frame + length);\n\treturn length + VHT_TLV_LEN;\n",
        new: "\t/* Experimental Wi-Fi 6 HE80 flag in Data Path State TLV (12): ext_flags |= 0x0100\n\t * (bit 0 of high byte at TLV value offset 14 when flags bit 0x8000 is set, #65). */\n\tif (announce_he && announce_width_mhz >= 80) {\n\t\tint dp = -1;\n\t\twalk_tlvs(frame, offset, length - fcs_len, TLV_DATA_PATH_STATE, &dp);\n\t\tif (dp >= 0) {\n\t\t\tint dp_len = (int) read_le16(frame + dp + 1);\n\t\t\tuint8_t *dp_val = frame + dp + TLV_HEADER_LEN;\n\t\t\tif (dp_len >= 15 && (read_le16(dp_val) & 0x8000u))\n\t\t\t\tdp_val[14] |= 0x01u;\n\t\t}\n\t}\n\t/* Only a frame that ends on a TLV, as OWL's do, can take one more. */\n\tif (announce_width_mhz < 80 || fcs_len || end != length || length + VHT_TLV_LEN > capacity)\n\t\treturn length;\n\twrite_vht_tlv(frame + length);\n\treturn length + VHT_TLV_LEN;\n",
        label: "TLV 12 HE80 ext_flags patch",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "int enable_he = 0;",
        old: "\tint short_guard_interval = 1;\n\tint option;\n\twinawdl_join_segments(DEFAULT_JOIN_WAIT_US);\n\twhile ((option = getopt(argc, argv, \"c:nrs:lj:v\")) != -1) {\n",
        new: "\tint short_guard_interval = 1;\n\tint enable_he = 0;\n\tunsigned long host_mtu = 1450;\n\tint option;\n\twinawdl_join_segments(DEFAULT_JOIN_WAIT_US);\n\twhile ((option = getopt(argc, argv, \"c:nrs:lj:HM:v\")) != -1) {\n",
        label: "main.c getopt -H and -M",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "option == 'H'",
        old: "\t\t} else if (option == 'j') {\n\t\t\twinawdl_join_segments(atoi(optarg));\n\t\t} else if (option == 'v') {\n",
        new: "\t\t} else if (option == 'j') {\n\t\t\twinawdl_join_segments(atoi(optarg));\n\t\t} else if (option == 'H') {\n\t\t\tenable_he = 1;\n\t\t} else if (option == 'M') {\n\t\t\thost_mtu = (unsigned long) atoi(optarg);\n\t\t\thost_if_set_mtu(host_mtu);\n\t\t} else if (option == 'v') {\n",
        label: "main.c handle -H and -M",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "frame_fixup_set_he(enable_he)",
        old: "\tframe_fixup_announce(streams == 2, short_guard_interval,\n\t\t\t     radio_client_width_mhz(winawdl_radio()));\n",
        new: "\tframe_fixup_announce(streams == 2, short_guard_interval,\n\t\t\t     radio_client_width_mhz(winawdl_radio()));\n\tframe_fixup_set_he(enable_he);\n\tif (enable_he || host_mtu != 1450)\n\t\tlog_info(\"experimental high-throughput: HE80=%d, MTU=%lu\", enable_he, host_mtu);\n",
        label: "main.c apply HE80 and log high-throughput",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "#define RING_BYTES 0x800000",
        old: "#define RING_BYTES 0x400000\n",
        new: "#define RING_BYTES 0x800000 /* nekodrop: 8 MiB Wintun ring for bursty HE80 throughput */\n",
        label: "host_if.c 8 MiB Wintun ring",
    },
    AwdlOp::Patch {
        rel: "awdl/win/radio_client.h",
        marker: "#define RADIO_CLIENT_MAX_FRAME 12800",
        old: "#define RADIO_CLIENT_MAX_FRAME 4096\n",
        new: "#define RADIO_CLIENT_MAX_FRAME 12800 /* nekodrop: fit 8/12 KiB RX A-MSDUs + radiotap */\n",
        label: "radio_client.h 12800-byte RX A-MSDU frame buffer",
    },
    AwdlOp::Patch {
        rel: "awdl/win/radio_client.c",
        marker: "RADIO_SHM_MAGIC",
        old: "#define SLOT_COUNT 2048\n",
        new: "#define SLOT_COUNT 2048\n#define PIPE_READ_BUF 65536\n#define RADIO_SHM_MAGIC 0x4E4B5348u\n#define RADIO_SHM_VERSION 1u\n#define RADIO_SHM_RING_SIZE (4u * 1024u * 1024u)\n#define RADIO_SHM_RING_MASK (RADIO_SHM_RING_SIZE - 1u)\n#define RADIO_LINK_CAP_SHM_GLOBAL 1u\n#define RADIO_LINK_CAP_SHM_LOCAL 2u\n\nstruct radio_shm_ring {\n\tvolatile LONG write_pos;\n\tvolatile LONG pad0[15];\n\tvolatile LONG read_pos;\n\tvolatile LONG waiting;\n\tvolatile LONG pad1[14];\n\tuint8_t data[RADIO_SHM_RING_SIZE];\n};\n\nstruct radio_shm_layout {\n\tuint32_t magic;\n\tuint32_t version;\n\tvolatile LONG epoch;\n\tvolatile LONG client_ready;\n\tuint32_t reserved[12];\n\tstruct radio_shm_ring rx;\n\tstruct radio_shm_ring tx;\n};\n_Static_assert(sizeof(struct radio_shm_ring) == 128u + RADIO_SHM_RING_SIZE, \"shm ring ABI\");\n_Static_assert(sizeof(struct radio_shm_layout) == 64u + 2u * sizeof(struct radio_shm_ring), \"shm layout ABI\");\n\nstatic void shm_write_bytes(uint8_t *ring, uint32_t pos, const uint8_t *src, uint32_t n) {\n\tuint32_t idx = pos & RADIO_SHM_RING_MASK;\n\tuint32_t first = RADIO_SHM_RING_SIZE - idx;\n\tif (first > n) first = n;\n\tmemcpy(ring + idx, src, first);\n\tif (n > first) memcpy(ring, src + first, n - first);\n}\n\nstatic void shm_read_bytes(const uint8_t *ring, uint32_t pos, uint8_t *dst, uint32_t n) {\n\tuint32_t idx = pos & RADIO_SHM_RING_MASK;\n\tuint32_t first = RADIO_SHM_RING_SIZE - idx;\n\tif (first > n) first = n;\n\tmemcpy(dst, ring + idx, first);\n\tif (n > first) memcpy(dst + first, ring, n - first);\n}\n",
        label: "radio_client.c SHM ring definitions",
    },
    AwdlOp::Patch {
        rel: "awdl/win/radio_client.c",
        marker: "struct radio_shm_layout *shm;",
        old: "\tvolatile LONG closing;\n\tvoid (*on_disconnect)(void);\n};\n",
        new: "\tvolatile LONG closing;\n\tvoid (*on_disconnect)(void);\n\tuint8_t *pipe_buf;\n\tDWORD pipe_pos, pipe_len;\n\tHANDLE shm_map;\n\tHANDLE shm_rx_event;\n\tHANDLE shm_tx_event;\n\tstruct radio_shm_layout *shm;\n};\n",
        label: "radio_client.c SHM & pipe buffer fields",
    },
    AwdlOp::Patch {
        rel: "awdl/win/radio_client.c",
        marker: "client->pipe_buf",
        old: "static BOOL read_exact(struct radio_client *client, void *data, DWORD length) {\n\tuint8_t *bytes = data;\n\twhile (length > 0) {\n\t\tOVERLAPPED io = {.hEvent = client->read_done};\n\t\tDWORD got = 0;\n\t\tBOOL started = ReadFile(client->pipe, bytes, length, &got, &io);\n\t\tif (!finish(client, &io, started, &got) || got == 0)\n\t\t\treturn FALSE;\n\t\tbytes += got;\n\t\tlength -= got;\n\t}\n\treturn TRUE;\n}\n",
        new: "static BOOL read_exact(struct radio_client *client, void *data, DWORD length) {\n\tuint8_t *bytes = data;\n\twhile (length > 0) {\n\t\tif (client->pipe_pos == client->pipe_len) {\n\t\t\tOVERLAPPED io = {.hEvent = client->read_done};\n\t\t\tDWORD got = 0;\n\t\t\tBOOL started = ReadFile(client->pipe, client->pipe_buf, PIPE_READ_BUF, &got, &io);\n\t\t\tif (!finish(client, &io, started, &got) || got == 0)\n\t\t\t\treturn FALSE;\n\t\t\tclient->pipe_pos = 0;\n\t\t\tclient->pipe_len = got;\n\t\t}\n\t\tDWORD avail = client->pipe_len - client->pipe_pos;\n\t\tDWORD step = length < avail ? length : avail;\n\t\tmemcpy(bytes, client->pipe_buf + client->pipe_pos, step);\n\t\tclient->pipe_pos += step;\n\t\tbytes += step;\n\t\tlength -= step;\n\t}\n\treturn TRUE;\n}\n\nstatic void try_open_shm(struct radio_client *client, uint8_t cap) {\n\tconst char *map_name = (cap & RADIO_LINK_CAP_SHM_GLOBAL) ? \"Global\\\\nekodrop-radio-shm-v1\"\n\t                     : (cap & RADIO_LINK_CAP_SHM_LOCAL)  ? \"Local\\\\nekodrop-radio-shm-v1\" : NULL;\n\tconst char *rx_name  = (cap & RADIO_LINK_CAP_SHM_GLOBAL) ? \"Global\\\\nekodrop-radio-shm-rx-v1\"\n\t                     : \"Local\\\\nekodrop-radio-shm-rx-v1\";\n\tconst char *tx_name  = (cap & RADIO_LINK_CAP_SHM_GLOBAL) ? \"Global\\\\nekodrop-radio-shm-tx-v1\"\n\t                     : \"Local\\\\nekodrop-radio-shm-tx-v1\";\n\tif (!map_name)\n\t\treturn;\n\tHANDLE map = OpenFileMappingA(FILE_MAP_ALL_ACCESS, FALSE, map_name);\n\tif (!map)\n\t\treturn;\n\tstruct radio_shm_layout *shm =\n\t    MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(struct radio_shm_layout));\n\tif (!shm || shm->magic != RADIO_SHM_MAGIC || shm->version != RADIO_SHM_VERSION) {\n\t\tif (shm) UnmapViewOfFile(shm);\n\t\tCloseHandle(map);\n\t\treturn;\n\t}\n\tHANDLE rx_ev = OpenEventA(SYNCHRONIZE | EVENT_MODIFY_STATE, FALSE, rx_name);\n\tHANDLE tx_ev = OpenEventA(SYNCHRONIZE | EVENT_MODIFY_STATE, FALSE, tx_name);\n\tif (!rx_ev || !tx_ev) {\n\t\tif (rx_ev) CloseHandle(rx_ev);\n\t\tif (tx_ev) CloseHandle(tx_ev);\n\t\tUnmapViewOfFile(shm);\n\t\tCloseHandle(map);\n\t\treturn;\n\t}\n\tclient->shm_map = map;\n\tclient->shm_rx_event = rx_ev;\n\tclient->shm_tx_event = tx_ev;\n\tclient->shm = shm;\n\tEnterCriticalSection(&client->queue_lock);\n\tif (client->count == 0 && client->slots) {\n\t\tfree(client->slots);\n\t\tclient->slots = NULL;\n\t}\n\tLeaveCriticalSection(&client->queue_lock);\n\tInterlockedExchange(&shm->rx.waiting, 1);\n\tMemoryBarrier();\n\tInterlockedExchange(&shm->client_ready, 1);\n\tlog_info(\"radio data plane: zero-pipe shared-memory rings active (4 MiB RX + 4 MiB TX)\");\n}\n",
        label: "radio_client.c buffered pipe read + try_open_shm",
    },
    AwdlOp::Patch {
        rel: "awdl/win/radio_client.c",
        marker: "try_open_shm(client, hello->reserved[0]);",
        old: "\t\tif (header.type == RADIO_LINK_RX) {\n\t\t\tqueue_frame(client, payload, header.length);\n\t\t} else if (header.type == RADIO_LINK_HELLO &&\n\t\t\t   header.length == sizeof(struct radio_link_hello)) {\n\t\t\tconst struct radio_link_hello *hello = (const void *) payload;\n\t\t\tclient->version = hello->version;\n\t\t\tclient->channel = hello->channel;\n\t\t\tclient->width_mhz = hello->width_mhz;\n\t\t\tSetEvent(client->hello_event);\n",
        new: "\t\tif (header.type == RADIO_LINK_RX) {\n\t\t\tif (!client->shm && client->slots)\n\t\t\t\tqueue_frame(client, payload, header.length);\n\t\t} else if (header.type == RADIO_LINK_HELLO &&\n\t\t\t   header.length == sizeof(struct radio_link_hello)) {\n\t\t\tconst struct radio_link_hello *hello = (const void *) payload;\n\t\t\tclient->version = hello->version;\n\t\t\tclient->channel = hello->channel;\n\t\t\tclient->width_mhz = hello->width_mhz;\n\t\t\ttry_open_shm(client, hello->reserved[0]);\n\t\t\tSetEvent(client->hello_event);\n",
        label: "radio_client.c negotiate SHM on HELLO",
    },
    AwdlOp::Patch {
        rel: "awdl/win/radio_client.c",
        marker: "client->pipe_buf = malloc(PIPE_READ_BUF);",
        old: "\tclient->slots = calloc(SLOT_COUNT, sizeof(*client->slots));\n",
        new: "\tclient->slots = calloc(SLOT_COUNT, sizeof(*client->slots));\n\tclient->pipe_buf = malloc(PIPE_READ_BUF);\n",
        label: "radio_client.c allocate pipe_buf",
    },
    AwdlOp::Patch {
        rel: "awdl/win/radio_client.c",
        marker: "if (client->shm)",
        old: "\tfree(client->slots);\n\tfree(client);\n",
        new: "\tif (client->shm) {\n\t\tInterlockedExchange(&client->shm->client_ready, 0);\n\t\tUnmapViewOfFile(client->shm);\n\t}\n\tif (client->shm_map) CloseHandle(client->shm_map);\n\tif (client->shm_rx_event) CloseHandle(client->shm_rx_event);\n\tif (client->shm_tx_event) CloseHandle(client->shm_tx_event);\n\tfree(client->pipe_buf);\n\tfree(client->slots);\n\tfree(client);\n",
        label: "radio_client.c close SHM handles",
    },
    AwdlOp::Patch {
        rel: "awdl/win/radio_client.c",
        marker: "client->shm_rx_event ? client->shm_rx_event",
        old: "void *radio_client_rx_event(const struct radio_client *client) {\n\treturn client->rx_event;\n}\n",
        new: "void *radio_client_rx_event(const struct radio_client *client) {\n\treturn client->shm_rx_event ? client->shm_rx_event : client->rx_event;\n}\n",
        label: "radio_client.c return SHM rx_event",
    },
    AwdlOp::Patch {
        rel: "awdl/win/radio_client.c",
        marker: "shm_pop_rx",
        old: "int radio_client_pop(struct radio_client *client, uint8_t *frame) {\n\tint length = 0;\n\tEnterCriticalSection(&client->queue_lock);\n\tif (client->count > 0) {\n\t\tconst struct slot *slot = &client->slots[client->head];\n\t\tlength = slot->length;\n\t\tmemcpy(frame, slot->frame, (size_t) length);\n\t\tclient->head = (client->head + 1) % SLOT_COUNT;\n\t\tclient->count--;\n\t}\n\tLeaveCriticalSection(&client->queue_lock);\n\treturn length;\n}\n\nint radio_client_has_frame(struct radio_client *client) {\n\tEnterCriticalSection(&client->queue_lock);\n\tint waiting = client->count > 0;\n\tLeaveCriticalSection(&client->queue_lock);\n\treturn waiting;\n}\n\nint radio_client_send(struct radio_client *client, uint16_t type, const uint8_t *payload,\n\t\t      uint32_t length) {\n",
        new: "static int shm_pop_rx(struct radio_client *client, uint8_t *frame) {\n\tstruct radio_shm_ring *ring = &client->shm->rx;\n\tfor (int attempt = 0; attempt < 2; attempt++) {\n\t\tuint32_t r = (uint32_t) ring->read_pos;\n\t\tuint32_t w = (uint32_t) InterlockedCompareExchange(&ring->write_pos, 0, 0);\n\t\tif (w == r) {\n\t\t\tif (attempt == 0) {\n\t\t\t\tResetEvent(client->shm_rx_event);\n\t\t\t\tInterlockedExchange(&ring->waiting, 1);\n\t\t\t\tMemoryBarrier();\n\t\t\t\tcontinue;\n\t\t\t}\n\t\t\treturn 0;\n\t\t}\n\t\tif (attempt == 1) {\n\t\t\tInterlockedExchange(&ring->waiting, 0);\n\t\t\tSetEvent(client->shm_rx_event);\n\t\t}\n\t\tMemoryBarrier();\n\t\tuint32_t len = 0;\n\t\tshm_read_bytes(ring->data, r, (uint8_t *) &len, 4u);\n\t\tuint32_t total = (4u + len + 3u) & ~3u;\n\t\tif (len == 0 || len > RADIO_CLIENT_MAX_FRAME || (w - r) < total) {\n\t\t\tInterlockedExchange(&ring->read_pos, (LONG) w);\n\t\t\treturn 0;\n\t\t}\n\t\tshm_read_bytes(ring->data, r + 4u, frame, len);\n\t\tMemoryBarrier();\n\t\tInterlockedExchange(&ring->read_pos, (LONG) (r + total));\n\t\treturn (int) len;\n\t}\n\treturn 0;\n}\n\nint radio_client_pop(struct radio_client *client, uint8_t *frame) {\n\tif (client->shm)\n\t\treturn shm_pop_rx(client, frame);\n\tint length = 0;\n\tEnterCriticalSection(&client->queue_lock);\n\tif (client->count > 0) {\n\t\tconst struct slot *slot = &client->slots[client->head];\n\t\tlength = slot->length;\n\t\tmemcpy(frame, slot->frame, (size_t) length);\n\t\tclient->head = (client->head + 1) % SLOT_COUNT;\n\t\tclient->count--;\n\t}\n\tLeaveCriticalSection(&client->queue_lock);\n\treturn length;\n}\n\nint radio_client_has_frame(struct radio_client *client) {\n\tif (client->shm) {\n\t\tstruct radio_shm_ring *ring = &client->shm->rx;\n\t\treturn (uint32_t) InterlockedCompareExchange(&ring->write_pos, 0, 0) !=\n\t\t       (uint32_t) ring->read_pos;\n\t}\n\tEnterCriticalSection(&client->queue_lock);\n\tint waiting = client->count > 0;\n\tLeaveCriticalSection(&client->queue_lock);\n\treturn waiting;\n}\n\nint radio_client_send(struct radio_client *client, uint16_t type, const uint8_t *payload,\n\t\t      uint32_t length) {\n\tif (type == RADIO_LINK_TX && client->shm && length > 0 && length <= RADIO_LINK_MAX_PAYLOAD) {\n\t\tstruct radio_shm_ring *ring = &client->shm->tx;\n\t\tuint32_t total = (4u + length + 3u) & ~3u;\n\t\tfor (int spins = 0; spins < 2000; spins++) {\n\t\t\tuint32_t w = (uint32_t) ring->write_pos;\n\t\t\tuint32_t r = (uint32_t) InterlockedCompareExchange(&ring->read_pos, 0, 0);\n\t\t\tif (RADIO_SHM_RING_SIZE - (w - r) >= total) {\n\t\t\t\tshm_write_bytes(ring->data, w, (const uint8_t *) &length, 4u);\n\t\t\t\tshm_write_bytes(ring->data, w + 4u, payload, length);\n\t\t\t\tMemoryBarrier();\n\t\t\t\tInterlockedExchange(&ring->write_pos, (LONG) (w + total));\n\t\t\t\tif (client->shm_tx_event && InterlockedCompareExchange(&ring->waiting, 0, 1) == 1)\n\t\t\t\t\tSetEvent(client->shm_tx_event);\n\t\t\t\treturn 0;\n\t\t\t}\n\t\t\tYieldProcessor();\n\t\t}\n\t\treturn 0; /* ring full under stall: drop rather than block AWDL sync */\n\t}\n",
        label: "radio_client.c lock-free SHM RX pop + TX push",
    },
    AwdlOp::Patch {
        rel: "awdl/win/ev_win.c",
        marker: "Fair poll: never starve later handles",
        old: "\tDWORD result = WaitForMultipleObjects(count, handles, FALSE, INFINITE);\n\tDWORD index = result - WAIT_OBJECT_0;\n\tif (index < count && watchers[index])\n\t\tev_feed_event(loop, watchers[index], EV_READ);\n",
        new: "\tDWORD result = WaitForMultipleObjects(count, handles, FALSE, INFINITE);\n\tDWORD index = result - WAIT_OBJECT_0;\n\tif (index < count && watchers[index])\n\t\tev_feed_event(loop, watchers[index], EV_READ);\n\t/* Fair poll: never starve later handles (e.g. host_fd TCP ACKs) behind\n\t * a persistently signaled manual-reset SHM RX event. */\n\tfor (DWORD i = index + 1; i < count; i++) {\n\t\tif (watchers[i] && WaitForSingleObject(handles[i], 0) == WAIT_OBJECT_0)\n\t\t\tev_feed_event(loop, watchers[i], EV_READ);\n\t}\n",
        label: "ev_win.c fair poll all ready handles",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "int handled = 0;",
        old: "int pcap_dispatch(pcap_t *handle, int count, pcap_handler callback, unsigned char *user) {\n\t(void) count;\n\tstatic uint8_t frame[RADIO_CLIENT_MAX_FRAME];\n\tint length = radio_client_pop(handle->radio, frame);\n\tif (length == 0 && merge.length) {\n\t\t/* The queue is empty, but the rest of an aggregate may still be\n\t\t * on its way from the radio. */\n\t\tif (frame_before_delivery())\n\t\t\tlength = radio_client_pop(handle->radio, frame);\n\t\telse\n\t\t\tdeliver_joined();\n\t}\n\tif (length == 0)\n\t\treturn 0;\n\tjoining.last_frame_us = now_us();\n\tlength = frame_fixup_received(frame, length);\n\tstatic uint8_t announced[SERVICE_BRIDGE_MAX_PACKET];\n\tint announced_len = service_bridge_packet(frame, length, announced);\n\tif (announced_len && host)\n\t\thost_if_write(host, announced, announced_len);\n\tstruct pcap_pkthdr header = {.caplen = (uint32_t) length, .len = (uint32_t) length};\n\tcallback(user, &header, frame);\n\treturn 1;\n}\n",
        new: "int pcap_dispatch(pcap_t *handle, int count, pcap_handler callback, unsigned char *user) {\n\t(void) count;\n\tstatic uint8_t frame[RADIO_CLIENT_MAX_FRAME];\n\tstatic uint8_t announced[SERVICE_BRIDGE_MAX_PACKET];\n\tint handled = 0;\n\twhile (handled < 32) {\n\t\tint length = radio_client_pop(handle->radio, frame);\n\t\tif (length == 0 && merge.length) {\n\t\t\t/* The queue is empty, but the rest of an aggregate may still be\n\t\t\t * on its way from the radio. */\n\t\t\tif (frame_before_delivery())\n\t\t\t\tlength = radio_client_pop(handle->radio, frame);\n\t\t\telse\n\t\t\t\tdeliver_joined();\n\t\t}\n\t\tif (length == 0)\n\t\t\tbreak;\n\t\tjoining.last_frame_us = now_us();\n\t\tlength = frame_fixup_received(frame, length);\n\t\tint announced_len = service_bridge_packet(frame, length, announced);\n\t\tif (announced_len && host)\n\t\t\thost_if_write(host, announced, announced_len);\n\t\tstruct pcap_pkthdr header = {.caplen = (uint32_t) length, .len = (uint32_t) length};\n\t\tcallback(user, &header, frame);\n\t\thandled++;\n\t}\n\treturn handled;\n}\n",
        label: "io_win.c batch up to 32 RX frames per pcap_dispatch",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/rx.c",
        marker: "nekodrop (#30, #66): +HTC control field",
        old: "\t\tcase IEEE80211_FTYPE_DATA | IEEE80211_STYPE_DATA | IEEE80211_STYPE_QOS_DATA:\n\t\t\tREAD_LE16(frame, 0, &qosc);\n\t\t\tBUF_STRIP(frame, IEEE80211_QOS_CTL_LEN);\n",
        new: "\t\tcase IEEE80211_FTYPE_DATA | IEEE80211_STYPE_DATA | IEEE80211_STYPE_QOS_DATA:\n\t\t\tREAD_LE16(frame, 0, &qosc);\n\t\t\tBUF_STRIP(frame, IEEE80211_QOS_CTL_LEN);\n\t\t\tif (fc & 0x8000u) /* nekodrop (#30, #66): +HTC control field */\n\t\t\t\tBUF_STRIP(frame, 4);\n",
        label: "owl rx.c strip +HTC control field when Order bit set",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/rx.c",
        marker: "nekodrop (#30, #66, v2): iOS/iPadOS/macOS TX A-MSDU",
        old: "\tif (!awdl_valid_llc_header(frame))\n\t\treturn RX_UNEXPECTED_FORMAT;\n",
        new: "\t/* nekodrop (#30, #66, v2): iOS/iPadOS/macOS TX A-MSDU bridge converter wraps\n\t * inner 802.3 AWDL length (< 0x0600) in an extra 8-byte RFC 1042 LLC/SNAP\n\t * header (aa aa 03 00 00 00 <be16 len>) ahead of AWDL's aa aa 03 00 17 f2 08 00\n\t * (PID 0x0800, big-endian). v1 compared the PID as 00 08 and never matched, so\n\t * these frames were still dropped. Unwrap any inner LLC/SNAP header; the\n\t * check below then logs what is really inside if it is not AWDL's. */\n\tif (buf_len(frame) >= 16 && buf_data(frame)[4] == 0x00 && buf_data(frame)[5] == 0x00 &&\n\t    buf_data(frame)[0] == 0xaa && buf_data(frame)[1] == 0xaa &&\n\t    buf_data(frame)[2] == 0x03 && buf_data(frame)[3] == 0x00) {\n\t\tuint16_t inner_len = ((uint16_t) buf_data(frame)[6] << 8) | buf_data(frame)[7];\n\t\tif (inner_len >= 16 && inner_len < 0x0600 && 8 + (int) inner_len <= buf_len(frame)) {\n\t\t\t/* The wrapped 802.3 frame is either the bare LLC part or a whole one\n\t\t\t * (DA, SA, length, then LLC); take whichever carries an LLC header. */\n\t\t\tint skip = !memcmp(buf_data(frame) + 8, \"\\xaa\\xaa\\x03\", 3) ? 8\n\t\t\t         : (inner_len >= 30 && !memcmp(buf_data(frame) + 22, \"\\xaa\\xaa\\x03\", 3)) ? 22 : 0;\n\t\t\tif (skip) {\n\t\t\t\tint keep = (int) inner_len - (skip - 8);\n\t\t\t\tbuf_strip(frame, skip);\n\t\t\t\tif (buf_len(frame) > keep)\n\t\t\t\t\tbuf_take(frame, buf_len(frame) - keep);\n\t\t\t}\n\t\t}\n\t}\n\tif (!awdl_valid_llc_header(frame)) {\n\t\t/* nekodrop (#30): the first bytes of a few frames we still cannot read,\n\t\t * so the next diagnostic report shows what the peer really sends. */\n\t\tstatic int dumped;\n\t\tif (dumped < 8) {\n\t\t\tchar hex[3 * 32 + 1] = \"\";\n\t\t\tint n = buf_len(frame) < 32 ? buf_len(frame) : 32;\n\t\t\tfor (int i = 0; i < n; i++) {\n\t\t\t\thex[3 * i] = \"0123456789abcdef\"[buf_data(frame)[i] >> 4];\n\t\t\t\thex[3 * i + 1] = \"0123456789abcdef\"[buf_data(frame)[i] & 15];\n\t\t\t\thex[3 * i + 2] = ' ';\n\t\t\t\thex[3 * i + 3] = 0;\n\t\t\t}\n\t\t\tlog_warn(\"llc: unreadable data frame %d/8 from %s, %d bytes: %s\", ++dumped, ether_ntoa(src), buf_len(frame), hex);\n\t\t}\n\t\treturn RX_UNEXPECTED_FORMAT;\n\t}\n",
        label: "owl rx.c unwrap RFC 1042-encapsulated 802.3 AWDL A-MSDU subframes",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/wire.c",
        marker: "if (!buf->data && len)",
        old: "struct buf *buf_new_owned(int len) {\n\tif (len < 0)\n\t\treturn NULL;\n\tstruct buf *buf = (struct buf *) malloc(sizeof(struct buf));\n\tbuf->data = (uint8_t *) malloc(len);\n\tbuf->orig = buf->data;\n\tbuf->len = len;\n\tbuf->owned = 1;\n\treturn buf;\n}\n\nconst struct buf *buf_new_const(const uint8_t *data, int len) {\n\tif (len < 0)\n\t\treturn NULL;\n\tstruct buf *buf = (struct buf *) malloc(sizeof(struct buf));\n",
        new: "struct buf *buf_new_owned(int len) {\n\tif (len < 0)\n\t\treturn NULL;\n\tstruct buf *buf = (struct buf *) malloc(sizeof(struct buf));\n\tif (!buf)\n\t\treturn NULL;\n\tbuf->data = (uint8_t *) malloc(len);\n\tif (!buf->data && len) {\n\t\tfree(buf);\n\t\treturn NULL;\n\t}\n\tbuf->orig = buf->data;\n\tbuf->len = len;\n\tbuf->owned = 1;\n\treturn buf;\n}\n\nconst struct buf *buf_new_const(const uint8_t *data, int len) {\n\tif (len < 0)\n\t\treturn NULL;\n\tstruct buf *buf = (struct buf *) malloc(sizeof(struct buf));\n\tif (!buf)\n\t\treturn NULL;\n",
        label: "owl wire.c NULL checks in buf_new_owned/buf_new_const",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/rx.h",
        marker: "struct awdl_rx_frames",
        old: "int awdl_rx_data(const struct buf *frame, struct buf ***out,\n                 const struct ether_addr *src, const struct ether_addr *dst, struct awdl_state *state);\n\nint awdl_rx_data_amsdu(const struct buf *frame, struct buf ***out,\n                       const struct ether_addr *src, const struct ether_addr *dst, struct awdl_state *state);\n\n/** @brief Receive and process AWDL action and data frame\n *\n * @param frame input frame\n * @param data if {@code frame} points to a valid AWDL data frame, will point to converted Ethernet frame after function returns\n * @param state\n * @return RX_OK\n */\nint awdl_rx(const struct buf *frame, struct buf ***data_frames, struct awdl_state *state);\n",
        new: "struct awdl_rx_frames {\n\tstruct buf **next;\n\tstruct buf **end;\n};\n\nint awdl_rx_data(const struct buf *frame, struct awdl_rx_frames *out,\n                 const struct ether_addr *src, const struct ether_addr *dst, struct awdl_state *state);\n\nint awdl_rx_data_amsdu(const struct buf *frame, struct awdl_rx_frames *out,\n                       const struct ether_addr *src, const struct ether_addr *dst, struct awdl_state *state);\n\n/** @brief Receive and process AWDL action and data frame\n *\n * @param frame input frame\n * @param data_frames output Ethernet frames in [next, end). The caller frees each\n *        appended frame, including when a later A-MSDU subframe fails to decode.\n * @param state\n * @return RX_OK\n */\nint awdl_rx(const struct buf *frame, struct awdl_rx_frames *data_frames, struct awdl_state *state);\n",
        label: "owl rx.h bounded struct awdl_rx_frames output",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/rx.c",
        marker: "if (!tlv_buf)\n\t\t\treturn RX_UNEXPECTED_VALUE;",
        old: "\twhile ((len = read_tlv(frame, 0, &tlv_type, &tlv_len, &tlv_value)) > 0) {\n\t\tconst struct buf *tlv_buf = buf_new_const(tlv_value, tlv_len);\n",
        new: "\twhile ((len = read_tlv(frame, 0, &tlv_type, &tlv_len, &tlv_value)) > 0) {\n\t\tconst struct buf *tlv_buf = buf_new_const(tlv_value, tlv_len);\n\t\tif (!tlv_buf)\n\t\t\treturn RX_UNEXPECTED_VALUE;\n",
        label: "owl rx.c NULL check on tlv_buf",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/rx.c",
        marker: "int awdl_rx_data(const struct buf *frame, struct awdl_rx_frames *out,",
        old: "int awdl_rx_data(const struct buf *frame, struct buf ***out, const struct ether_addr *src,\n",
        new: "int awdl_rx_data(const struct buf *frame, struct awdl_rx_frames *out, const struct ether_addr *src,\n",
        label: "owl rx.c awdl_rx_data bounded output signature",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/rx.c",
        marker: "buf_new_owned(2 * ETHER_ADDR_LEN + 2 + buf_len(frame))",
        old: "\t**out = buf_new_owned(ETHER_MAX_LEN);\n\n\t/* TODO use checked write methods */\n\toffset += write_ether_addr(**out, offset, dst);\n\toffset += write_ether_addr(**out, offset, src);\n\toffset += write_be16(**out, offset, ether_type);\n\t/* TODO avoid copying bytes */\n\toffset += write_bytes(**out, offset, buf_data(frame), buf_len(frame));\n\n\t(*out)++;\n",
        new: "\tif (out->next == out->end)\n\t\treturn RX_UNEXPECTED_VALUE;\n\tstruct buf *ethernet = buf_new_owned(2 * ETHER_ADDR_LEN + 2 + buf_len(frame));\n\tif (!ethernet)\n\t\treturn RX_UNEXPECTED_VALUE;\n\toffset += write_ether_addr(ethernet, offset, dst);\n\toffset += write_ether_addr(ethernet, offset, src);\n\toffset += write_be16(ethernet, offset, ether_type);\n\tif (write_bytes(ethernet, offset, buf_data(frame), buf_len(frame)) < 0) {\n\t\tbuf_free(ethernet);\n\t\treturn RX_UNEXPECTED_FORMAT;\n\t}\n\t*out->next++ = ethernet;\n",
        label: "owl rx.c bounds check and exact-sized Ethernet allocation",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/rx.c",
        marker: "int awdl_rx_data_amsdu(const struct buf *frame, struct awdl_rx_frames *out,",
        old: "int awdl_rx_data_amsdu(const struct buf *frame, struct buf ***out, const struct ether_addr *src __attribute__((unused)),\n",
        new: "int awdl_rx_data_amsdu(const struct buf *frame, struct awdl_rx_frames *out, const struct ether_addr *src __attribute__((unused)),\n",
        label: "owl rx.c awdl_rx_data_amsdu bounded output signature",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/rx.c",
        marker: "if (!subframe)\n\t\t\treturn RX_UNEXPECTED_VALUE;",
        old: "\t\t/* create subview of buf */\n\t\tsubframe = buf_new_const(buf_data(frame), len_a);\n",
        new: "\t\t/* create subview of buf */\n\t\tsubframe = buf_new_const(buf_data(frame), len_a);\n\t\tif (!subframe)\n\t\t\treturn RX_UNEXPECTED_VALUE;\n",
        label: "owl rx.c NULL check on A-MSDU subframe",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/rx.c",
        marker: "int awdl_rx(const struct buf *frame, struct awdl_rx_frames *data_frame,",
        old: "int awdl_rx(const struct buf *frame, struct buf ***data_frame, struct awdl_state *state) {\n\tconst struct ieee80211_hdr *ieee80211;\n\tconst struct ether_addr *from, *to;\n\tuint16_t fc, qosc; /* frame and QoS control */\n\tsigned char rssi;\n\tuint64_t tsft;\n\tuint8_t flags;\n",
        new: "int awdl_rx(const struct buf *frame, struct awdl_rx_frames *data_frame, struct awdl_state *state) {\n\tconst struct ieee80211_hdr *ieee80211;\n\tconst struct ether_addr *from, *to;\n\tuint16_t fc, qosc; /* frame and QoS control */\n\tsigned char rssi = 0;\n\tuint64_t tsft;\n\tuint8_t flags = 0;\n",
        label: "owl rx.c bounded awdl_rx signature and initialized rssi/flags",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/daemon/core.c",
        marker: "struct awdl_rx_frames data = {packets, packets + 512};",
        old: "void awdl_receive_frame(uint8_t *user, const struct pcap_pkthdr *hdr, const uint8_t *buf) {\n#define MAX_NUM_AMPDU 16 /* TODO lookup this constant from the standard */\n\tstruct daemon_state *state = (void *) user;\n\tint result;\n\tconst struct buf *frame = buf_new_const(buf, hdr->caplen);\n\tstruct buf *data_arr[MAX_NUM_AMPDU];\n\tstruct buf **data = &data_arr[0];\n\tresult = awdl_rx(frame, &data, &state->awdl_state);\n\tif (result == RX_OK) {\n\t\tfor (struct buf **data_start = &data_arr[0]; data_start < data; data_start++) {\n\t\t\thost_send(&state->io, buf_data(*data_start), buf_len(*data_start));\n\t\t\tbuf_free(*data_start);\n\t\t}\n\t} else if (result < RX_OK) {\n",
        new: "void awdl_receive_frame(uint8_t *user, const struct pcap_pkthdr *hdr, const uint8_t *buf) {\n\tstruct daemon_state *state = (void *) user;\n\tconst struct buf *frame = buf_new_const(buf, hdr->caplen);\n\tif (!frame)\n\t\treturn;\n\t/* Every nonfinal A-MSDU subframe occupies at least 32 bytes (Ethernet\n\t * subheader, LLC, AWDL, alignment). 512 pointers cover a 16 KiB MPDU. */\n\tstruct buf *packets[512];\n\tstruct awdl_rx_frames data = {packets, packets + 512};\n\tint result = awdl_rx(frame, &data, &state->awdl_state);\n\tfor (struct buf **packet = packets; packet < data.next; packet++) {\n\t\tif (result == RX_OK)\n\t\t\thost_send(&state->io, buf_data(*packet), buf_len(*packet));\n\t\tbuf_free(*packet);\n\t}\n\tif (result < RX_OK) {\n",
        label: "owl core.c 512-entry bounded RX vector and unconditional cleanup",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_frame.h",
        marker: "host_frame_take_learned",
        old: "const uint8_t *host_frame_ip6(const uint8_t *frame, int frame_len, int *packet_len);\n",
        new: "const uint8_t *host_frame_ip6(const uint8_t *frame, int frame_len, int *packet_len);\n\n/* nekodrop (#30): host_frame_ip6 remembers the MAC each link-local source\n * sends from when its address names another, and host_frame_from_ip6 sends\n * there.  Returns 1 once for each new or changed pairing, with what it was. */\nint host_frame_take_learned(uint8_t ip6[16], uint8_t mac[6]);\n",
        label: "host_frame.h learned peer MACs",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_frame.c",
        marker: "nekodrop (#30): learned peer MACs",
        old: "static int mac_for_destination(const uint8_t *ip6, uint8_t *mac) {\n\tif (ip6[0] == 0xff) {\n\t\t/* RFC 2464: 33:33 followed by the last four address bytes. */\n\t\tmac[0] = mac[1] = 0x33;\n\t\tmemcpy(mac + 2, ip6 + 12, 4);\n\t\treturn 0;\n\t}\n",
        new: "/* nekodrop (#30): learned peer MACs, for link-local sources whose address\n * names another MAC than the one they send from. */\n#define LEARNED_MAX 32\nstatic struct {\n\tuint8_t ip6[16];\n\tuint8_t mac[MAC_LEN];\n} learned[LEARNED_MAX];\nstatic int learned_count, learned_next, learned_fresh = -1;\n\nstatic int eui64_mac(const uint8_t *ip6, uint8_t *mac) {\n\tif (ip6[11] != 0xff || ip6[12] != 0xfe)\n\t\treturn -1;\n\tmac[0] = ip6[8] ^ 0x02;\n\tmac[1] = ip6[9];\n\tmac[2] = ip6[10];\n\tmemcpy(mac + 3, ip6 + 13, 3);\n\treturn 0;\n}\n\nstatic int learned_find(const uint8_t *ip6) {\n\tfor (int i = 0; i < learned_count; i++)\n\t\tif (memcmp(learned[i].ip6, ip6, 16) == 0)\n\t\t\treturn i;\n\treturn -1;\n}\n\nstatic void learn(const uint8_t *ip6, const uint8_t *mac) {\n\tif (memcmp(ip6, link_local_prefix, sizeof(link_local_prefix)) != 0 || (mac[0] & 1))\n\t\treturn;\n\tint i = learned_find(ip6);\n\tif (i >= 0) {\n\t\tif (memcmp(learned[i].mac, mac, MAC_LEN) != 0) {\n\t\t\tmemcpy(learned[i].mac, mac, MAC_LEN);\n\t\t\tlearned_fresh = i;\n\t\t}\n\t\treturn;\n\t}\n\tuint8_t named[MAC_LEN];\n\tif (eui64_mac(ip6, named) == 0 && memcmp(named, mac, MAC_LEN) == 0)\n\t\treturn;\n\ti = learned_count < LEARNED_MAX ? learned_count++ : learned_next++ % LEARNED_MAX;\n\tmemcpy(learned[i].ip6, ip6, 16);\n\tmemcpy(learned[i].mac, mac, MAC_LEN);\n\tlearned_fresh = i;\n}\n\nint host_frame_take_learned(uint8_t ip6[16], uint8_t mac[6]) {\n\tif (learned_fresh < 0)\n\t\treturn 0;\n\tmemcpy(ip6, learned[learned_fresh].ip6, 16);\n\tmemcpy(mac, learned[learned_fresh].mac, MAC_LEN);\n\tlearned_fresh = -1;\n\treturn 1;\n}\n\nstatic int mac_for_destination(const uint8_t *ip6, uint8_t *mac) {\n\tif (ip6[0] == 0xff) {\n\t\t/* RFC 2464: 33:33 followed by the last four address bytes. */\n\t\tmac[0] = mac[1] = 0x33;\n\t\tmemcpy(mac + 2, ip6 + 12, 4);\n\t\treturn 0;\n\t}\n\tint known = learned_find(ip6);\n\tif (known >= 0) {\n\t\tmemcpy(mac, learned[known].mac, MAC_LEN);\n\t\treturn 0;\n\t}\n",
        label: "host_frame.c learned peer MACs",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_frame.c",
        marker: "learn(packet + 8, frame + MAC_LEN);",
        old: "\t*packet_len = length;\n\treturn packet;\n",
        new: "\t*packet_len = length;\n\tlearn(packet + 8, frame + MAC_LEN);\n\treturn packet;\n",
        label: "host_frame.c learn from received frames",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "host_frame_take_learned(",
        old: "\tconst uint8_t *packet = host_frame_ip6(buf, len, &packet_len);\n\tif (!host || !packet)\n\t\treturn 0;\n",
        new: "\tconst uint8_t *packet = host_frame_ip6(buf, len, &packet_len);\n\tif (!host || !packet)\n\t\treturn 0;\n\tuint8_t learned_ip6[16], learned_mac[6];\n\tif (host_frame_take_learned(learned_ip6, learned_mac))\n\t\tlog_info(\"fe80::%02x%02x:%02x%02x:%02x%02x:%02x%02x sends from \"\n\t\t\t \"%02x:%02x:%02x:%02x:%02x:%02x, not the MAC its address names; \"\n\t\t\t \"replies go there\",\n\t\t\t learned_ip6[8], learned_ip6[9], learned_ip6[10], learned_ip6[11],\n\t\t\t learned_ip6[12], learned_ip6[13], learned_ip6[14], learned_ip6[15],\n\t\t\t learned_mac[0], learned_mac[1], learned_mac[2], learned_mac[3],\n\t\t\t learned_mac[4], learned_mac[5]);\n",
        label: "io_win.c log learned peer MACs",
    },
    AwdlOp::Patch {
        rel: "awdl/win/win_internal.h",
        marker: "winawdl_unicast_rx",
        old: "unsigned long long winawdl_segments_joined(void);\n",
        new: "unsigned long long winawdl_segments_joined(void);\n/* nekodrop: data frames addressed to us alone that went to the host. */\nunsigned long long winawdl_unicast_rx(void);\n",
        label: "win_internal.h unicast rx counter",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "winawdl_unicast_rx(void)",
        old: "unsigned long long winawdl_segments_joined(void) {\n\treturn joining.joined;\n}\n",
        new: "unsigned long long winawdl_segments_joined(void) {\n\treturn joining.joined;\n}\n\nstatic unsigned long long unicast_rx;\n\nunsigned long long winawdl_unicast_rx(void) {\n\treturn unicast_rx;\n}\n",
        label: "io_win.c unicast rx counter",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "unicast_rx++;",
        old: "\tif (host_frame_take_learned(learned_ip6, learned_mac))\n",
        new: "\tif (!(buf[0] & 1))\n\t\tunicast_rx++;\n\tif (host_frame_take_learned(learned_ip6, learned_mac))\n",
        label: "io_win.c count unicast rx",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "unicast rx %llu",
        old: "\tlog_info(\"peers %d | rx action %llu, data %llu%s | tx action %llu, data %llu | \"\n\t\t \"sync tree %s\",\n\t\t awdl_peers_length(state->awdl_state.peers.peers), stats->rx_action, stats->rx_data,\n\t\t joined, stats->tx_action, stats->tx_data, tree);\n",
        new: "\tlog_info(\"peers %d | rx action %llu, data %llu%s | tx action %llu, data %llu | \"\n\t\t \"unicast rx %llu | sync tree %s\",\n\t\t awdl_peers_length(state->awdl_state.peers.peers), stats->rx_action, stats->rx_data,\n\t\t joined, stats->tx_action, stats->tx_data, winawdl_unicast_rx(), tree);\n",
        label: "main.c print unicast rx",
    },
    AwdlOp::Patch {
        rel: "awdl/win/win_internal.h",
        marker: "winawdl_set_fixed_mac",
        old: "#pragma once\n\nstruct radio_client;\n",
        new: "#pragma once\n\nstruct radio_client;\n\n/* nekodrop (#142): use this address for AWDL instead of a random one;\n * \"xx:xx:xx:xx:xx:xx\", locally administered and unicast. 0 on success. */\nint winawdl_set_fixed_mac(const char *text);\n",
        label: "win_internal.h fixed AWDL address",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "nekodrop (#142): the AWDL address the service derived",
        old: "#include <bcrypt.h>\n#include <errno.h>\n#include <string.h>\n",
        new: "#include <bcrypt.h>\n#include <errno.h>\n#include <stdio.h>\n#include <string.h>\n\n/* nekodrop (#142): the AWDL address the service derived for this machine.\n * A fresh random one per run makes every peer's neighbour cache and mDNS\n * record stale, so they keep answering on an address that is gone. */\nstatic struct ether_addr fixed_ether_addr;\nstatic int fixed_ether_addr_set;\n\nint winawdl_set_fixed_mac(const char *text) {\n\tunsigned v[ETHER_ADDR_LEN];\n\tint i;\n\n\tif (sscanf(text, \"%x:%x:%x:%x:%x:%x\", &v[0], &v[1], &v[2], &v[3], &v[4],\n\t\t   &v[5]) != ETHER_ADDR_LEN)\n\t\treturn -EINVAL;\n\tfor (i = 0; i < ETHER_ADDR_LEN; i++) {\n\t\tif (v[i] > 0xff)\n\t\t\treturn -EINVAL;\n\t\tfixed_ether_addr.ether_addr_octet[i] = (uint8_t) v[i];\n\t}\n\t/* Locally administered and unicast: never a real card's address. */\n\tif (!(fixed_ether_addr.ether_addr_octet[0] & 0x02) ||\n\t    (fixed_ether_addr.ether_addr_octet[0] & 0x01))\n\t\treturn -EINVAL;\n\tfixed_ether_addr_set = 1;\n\treturn 0;\n}\n",
        label: "io_win.c fixed AWDL address parser",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "static int choose_ether_addr",
        old: "\taddr->ether_addr_octet[0] = (uint8_t) ((addr->ether_addr_octet[0] | 0x02) & 0xFE);\n\treturn 0;\n}\n",
        new: "\taddr->ether_addr_octet[0] = (uint8_t) ((addr->ether_addr_octet[0] | 0x02) & 0xFE);\n\treturn 0;\n}\n\n/* The address the service asked for, or a random one. */\nstatic int choose_ether_addr(struct ether_addr *addr) {\n\tif (fixed_ether_addr_set) {\n\t\t*addr = fixed_ether_addr;\n\t\treturn 0;\n\t}\n\treturn random_ether_addr(addr);\n}\n",
        label: "io_win.c choose the fixed AWDL address",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "choose_ether_addr(&state->if_ether_addr)",
        old: "\tif (random_ether_addr(&state->if_ether_addr) < 0 ||\n",
        new: "\tif (choose_ether_addr(&state->if_ether_addr) < 0 ||\n",
        label: "io_win.c use the fixed AWDL address",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "getopt(argc, argv, \"a:c:nrs:lj:HM:",
        old: "\twhile ((option = getopt(argc, argv, \"c:nrs:lj:HM:v\")) != -1) {\n",
        new: "\twhile ((option = getopt(argc, argv, \"a:c:nrs:lj:HM:v\")) != -1) {\n",
        label: "main.c getopt -a",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "option == 'a'",
        old: "\t\t} else if (option == 'v') {\n",
        new: "\t\t} else if (option == 'a') {\n\t\t\tif (winawdl_set_fixed_mac(optarg) < 0) {\n\t\t\t\tfprintf(stderr, \"awdld: -a wants xx:xx:xx:xx:xx:xx, locally \"\n\t\t\t\t\t\t \"administered\\n\");\n\t\t\t\treturn EXIT_FAILURE;\n\t\t\t}\n\t\t} else if (option == 'v') {\n",
        label: "main.c handle -a",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "[-a mac]",
        old: "\t\t\t\t\"usage: %s [-c 6|44|149] [-n] [-r] [-s 1|2] [-l] [-j us] [-v] \"\n",
        new: "\t\t\t\t\"usage: %s [-c 6|44|149] [-a mac] [-n] [-r] [-s 1|2] [-l] [-j us] [-v] \"\n",
        label: "main.c usage -a",
    },
    AwdlOp::Patch {
        rel: "awdl/win/ev_win.c",
        marker: "poll_ready_ios(loop);",
        old: "void ev_run(struct ev_loop *loop, int flags) {\n\t(void) flags;\n\twhile (!loop->stop) {\n\t\trun_pending(loop);\n\t\trun_due_timers(loop);\n\t\tif (loop->pending_count == 0)\n\t\t\twait_for_work(loop);\n\t}\n}\n",
        new: "static void poll_ready_ios(struct ev_loop *loop) {\n\t/* When a busy watcher re-feeds itself (pending_count > 0), wait_for_work is\n\t * skipped; non-blocking poll remaining I/O watchers (e.g. host_fd TCP ACKs)\n\t * so outbound ACKs are never starved behind continuous RX bursts. */\n\tfor (int i = 0; i < MAX_IOS; i++) {\n\t\tev_io *io = loop->ios[i];\n\t\tif (!io)\n\t\t\tcontinue;\n\t\tint queued = 0;\n\t\tfor (int j = 0; j < loop->pending_count; j++) {\n\t\t\tif (loop->pending[j].watcher == (ev_watcher *) io) {\n\t\t\t\tqueued = 1;\n\t\t\t\tbreak;\n\t\t\t}\n\t\t}\n\t\tif (queued)\n\t\t\tcontinue;\n\t\tHANDLE h = handle_for_fd(loop, io->fd);\n\t\tif (h && WaitForSingleObject(h, 0) == WAIT_OBJECT_0)\n\t\t\tev_feed_event(loop, io, EV_READ);\n\t}\n}\n\nvoid ev_run(struct ev_loop *loop, int flags) {\n\t(void) flags;\n\twhile (!loop->stop) {\n\t\trun_pending(loop);\n\t\trun_due_timers(loop);\n\t\tif (loop->pending_count == 0)\n\t\t\twait_for_work(loop);\n\t\telse\n\t\t\tpoll_ready_ios(loop);\n\t}\n}\n",
        label: "ev_win.c poll remaining ready I/O handles when pending_count > 0",
    },
    AwdlOp::Patch {
        rel: "awdl/win/win_internal.h",
        marker: "winawdl_host_drops",
        old: "unsigned long long winawdl_unicast_rx(void);\n",
        new: "unsigned long long winawdl_unicast_rx(void);\n/* Packets dropped because the Wintun host ring was full. */\nunsigned long long winawdl_host_drops(void);\n",
        label: "win_internal.h host drop counter",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "winawdl_host_drops(void)",
        old: "unsigned long long winawdl_unicast_rx(void) {\n\treturn unicast_rx;\n}\n",
        new: "unsigned long long winawdl_unicast_rx(void) {\n\treturn unicast_rx;\n}\n\nstatic unsigned long long host_drops;\n\nunsigned long long winawdl_host_drops(void) {\n\treturn host_drops;\n}\n\nstatic int write_to_host(const uint8_t *packet, int length) {\n\tif (host_if_write(host, packet, length) < 0) {\n\t\thost_drops++;\n\t\treturn -ENOBUFS;\n\t}\n\treturn 0;\n}\n",
        label: "io_win.c add host_drops counter and write_to_host helper",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "write_to_host(packet, length);",
        old: "static void deliver_joined(void) {\n\tstatic uint8_t packet[TCP_MERGE_MAX_PACKET];\n\tint length = tcp_merge_take(&merge, packet);\n\tif (length && host)\n\t\thost_if_write(host, packet, length);\n}\n",
        new: "static void deliver_joined(void) {\n\tstatic uint8_t packet[TCP_MERGE_MAX_PACKET];\n\tint length = tcp_merge_take(&merge, packet);\n\tif (length && host)\n\t\twrite_to_host(packet, length);\n}\n",
        label: "io_win.c count host drops in deliver_joined",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "write_to_host(announced, announced_len);",
        old: "\t\tint announced_len = service_bridge_packet(frame, length, announced);\n\t\tif (announced_len && host)\n\t\t\thost_if_write(host, announced, announced_len);\n",
        new: "\t\tint announced_len = service_bridge_packet(frame, length, announced);\n\t\tif (announced_len && host)\n\t\t\twrite_to_host(announced, announced_len);\n",
        label: "io_win.c count host drops in pcap_dispatch service_bridge",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "return write_to_host(packet, packet_len);",
        old: "\t\t\tif (!tcp_merge_offer(&merge, packet, packet_len))\n\t\t\t\treturn host_if_write(host, packet, packet_len) < 0 ? -ENOBUFS : 0;\n\t\t}\n\t\tif (continued)\n\t\t\tjoining.joined++;\n\t\telse\n\t\t\tjoining.since_us = now_us();\n\t\tif (merge.closed)\n\t\t\tdeliver_joined();\n\t\treturn 0;\n\t}\n\treturn host_if_write(host, packet, packet_len) < 0 ? -ENOBUFS : 0;\n",
        new: "\t\t\tif (!tcp_merge_offer(&merge, packet, packet_len))\n\t\t\t\treturn write_to_host(packet, packet_len);\n\t\t}\n\t\tif (continued)\n\t\t\tjoining.joined++;\n\t\telse\n\t\t\tjoining.since_us = now_us();\n\t\tif (merge.closed)\n\t\t\tdeliver_joined();\n\t\treturn 0;\n\t}\n\treturn write_to_host(packet, packet_len);\n",
        label: "io_win.c count host drops in host_send",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "winawdl_host_drops()",
        old: "\tlog_info(\"peers %d | rx action %llu, data %llu%s | tx action %llu, data %llu | \"\n\t\t \"unicast rx %llu | sync tree %s\",\n\t\t awdl_peers_length(state->awdl_state.peers.peers), stats->rx_action, stats->rx_data,\n\t\t joined, stats->tx_action, stats->tx_data, winawdl_unicast_rx(), tree);\n",
        new: "\tchar host_drop[48] = \"\";\n\tif (winawdl_host_drops())\n\t\tsnprintf(host_drop, sizeof(host_drop), \" | host drop %llu\", winawdl_host_drops());\n\tlog_info(\"peers %d | rx action %llu, data %llu%s | tx action %llu, data %llu | \"\n\t\t \"unicast rx %llu%s | sync tree %s\",\n\t\t awdl_peers_length(state->awdl_state.peers.peers), stats->rx_action, stats->rx_data,\n\t\t joined, stats->tx_action, stats->tx_data, winawdl_unicast_rx(), host_drop, tree);\n",
        label: "main.c print Wintun host drops when non-zero",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/state.h",
        marker: "char country_code[3];",
        old: "\tchar name[HOST_NAME_LENGTH_MAX + 1];\n",
        new: "\tchar name[HOST_NAME_LENGTH_MAX + 1];\n\tchar country_code[3];\n",
        label: "owl state.h country_code field",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/state.c",
        marker: "state->country_code[0] = 'U';",
        old: "\tstrncpy(state->name, hostname, HOST_NAME_LENGTH_MAX);\n",
        new: "\tstrncpy(state->name, hostname, HOST_NAME_LENGTH_MAX);\n\tstate->country_code[0] = 'U';\n\tstate->country_code[1] = 'S';\n\tstate->country_code[2] = '\\0';\n",
        label: "owl state.c initialize default country_code to US",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/rx.c",
        marker: "state->country_code[0] = src->country_code[0];",
        old: "int awdl_handle_data_path_state_tlv(struct awdl_peer *src, const struct buf *val,\n                                    struct awdl_state *state __attribute__((unused))) {\n\tuint16_t flags;\n\tint offset = 0;\n\tREAD_LE16(val, offset, &flags);\n\toffset += 2;\n\n\tif (flags & AWDL_DATA_PATH_FLAG_COUNTRY_CODE) {\n\t\tREAD_BYTES_COPY(val, offset, (uint8_t *) src->country_code, 3);\n\t\toffset += 3;\n\t}\n",
        new: "int awdl_handle_data_path_state_tlv(struct awdl_peer *src, const struct buf *val,\n                                    struct awdl_state *state) {\n\tuint16_t flags;\n\tint offset = 0;\n\tREAD_LE16(val, offset, &flags);\n\toffset += 2;\n\n\tif (flags & AWDL_DATA_PATH_FLAG_COUNTRY_CODE) {\n\t\tREAD_BYTES_COPY(val, offset, (uint8_t *) src->country_code, 3);\n\t\toffset += 3;\n\t\tif (state && src->country_code[0] >= 'A' && src->country_code[0] <= 'Z' &&\n\t\t    src->country_code[1] >= 'A' && src->country_code[1] <= 'Z' &&\n\t\t    !(src->country_code[0] == 'X' && src->country_code[1] == '0')) {\n\t\t\tstate->country_code[0] = src->country_code[0];\n\t\t\tstate->country_code[1] = src->country_code[1];\n\t\t\tstate->country_code[2] = '\\0';\n\t\t}\n\t}\n",
        label: "owl rx.c inherit valid 2-letter peer country code in TLV 12",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/sync.c",
        marker: "(delta_us + 512u) >> 10",
        old: "uint16_t awdl_sync_next_aw_tu(uint64_t now_usec, const struct awdl_sync_state *state) {\n\tuint64_t eaw_period = state->presence_mode * state->aw_period;\n\tuint64_t time_since = ieee80211_usec_to_tu(now_usec - state->last_update);\n\tuint64_t next_aw_tu = eaw_period - (time_since % eaw_period);\n\treturn (uint16_t) next_aw_tu;\n}\n\nuint64_t awdl_sync_next_aw_us(uint64_t now_usec, const struct awdl_sync_state *state) {\n\tuint64_t eaw_period = ieee80211_tu_to_usec(state->presence_mode * state->aw_period);\n\tuint64_t time_since = now_usec - state->last_update;\n\tuint64_t next_aw_us = eaw_period - (time_since % eaw_period);\n\treturn next_aw_us;\n}\n\nuint16_t awdl_sync_current_aw(uint64_t now_usec, const struct awdl_sync_state *state) {\n\tuint64_t eaw_period = state->presence_mode * state->aw_period;\n\tuint64_t time_since = ieee80211_usec_to_tu(now_usec - state->last_update);\n",
        new: "uint16_t awdl_sync_next_aw_tu(uint64_t now_usec, const struct awdl_sync_state *state) {\n\tuint64_t eaw_period = state->presence_mode * state->aw_period;\n\tuint64_t delta_us = (now_usec >= state->last_update) ? (now_usec - state->last_update) : 0;\n\tuint64_t time_since = (delta_us + 512u) >> 10;\n\tuint64_t next_aw_tu = eaw_period - (time_since % eaw_period);\n\treturn (uint16_t) next_aw_tu;\n}\n\nuint64_t awdl_sync_next_aw_us(uint64_t now_usec, const struct awdl_sync_state *state) {\n\tuint64_t eaw_period = ieee80211_tu_to_usec(state->presence_mode * state->aw_period);\n\tuint64_t time_since = (now_usec >= state->last_update) ? (now_usec - state->last_update) : 0;\n\tuint64_t next_aw_us = eaw_period - (time_since % eaw_period);\n\treturn next_aw_us;\n}\n\nuint16_t awdl_sync_current_aw(uint64_t now_usec, const struct awdl_sync_state *state) {\n\tuint64_t eaw_period = state->presence_mode * state->aw_period;\n\tuint64_t delta_us = (now_usec >= state->last_update) ? (now_usec - state->last_update) : 0;\n\tuint64_t time_since = (delta_us + 512u) >> 10;\n",
        label: "owl sync.c rounded TU conversion and underflow guard",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/tx.c",
        marker: "static uint64_t g_tx_snap_us;",
        old: "int awdl_init_action(uint8_t *buf, enum awdl_action_type type) {\n\tstruct awdl_action *af = (struct awdl_action *) buf;\n\n\tuint32_t steady_time = (uint32_t) clock_time_us(); /* TODO awdl_init_* methods should not call clock_time_us() themselves but rather be given as parameter to avoid inconsistent calculation of stuff, e.g., fields in sync parameters should be calculated based on the timestamp indicated in af->target_tx */\n",
        new: "static uint64_t g_tx_snap_us;\n\nstatic int awdl_is_slave_5g(const struct awdl_state *state) {\n\tuint8_t ch = awdl_chan_num(state->channel.master, state->channel.enc);\n\treturn state->election.height > 0 && (ch == 44 || ch == 149);\n}\n\nint awdl_init_action(uint8_t *buf, enum awdl_action_type type) {\n\tstruct awdl_action *af = (struct awdl_action *) buf;\n\n\tuint64_t now_ts = clock_time_us();\n\tg_tx_snap_us = now_ts;\n\tuint32_t steady_time = (uint32_t) now_ts;\n",
        label: "owl tx.c single timestamp snapshot and slave_5g helper",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/tx.c",
        marker: "awdl_is_slave_5g(state) && i == 8",
        old: "\tfor (int i = 0; i < AWDL_CHANSEQ_LENGTH; i++) {\n\t\t/* copy based on length */\n\t\tmemcpy(buf + offset, &(state->channel.sequence[i]), enc_len);\n\t\toffset += enc_len;\n\t}\n",
        new: "\tfor (int i = 0; i < AWDL_CHANSEQ_LENGTH; i++) {\n\t\tif (awdl_is_slave_5g(state) && i == 8 && state->channel.enc == AWDL_CHAN_ENC_OPCLASS) {\n\t\t\tstruct awdl_chan ch6 = CHAN_OPCLASS_6;\n\t\t\tmemcpy(buf + offset, &ch6, enc_len);\n\t\t} else {\n\t\t\tmemcpy(buf + offset, &(state->channel.sequence[i]), enc_len);\n\t\t}\n\t\toffset += enc_len;\n\t}\n",
        label: "owl tx.c Apple-compatible Slave TLV18 slot 8 = ch 6 (local RF stays 5 GHz)",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/tx.c",
        marker: "int slave_5g = awdl_is_slave_5g(state);",
        old: "\tnow = clock_time_us();\n\n\ttlv->type = AWDL_SYNCHRONIZATON_PARAMETERS_TLV;\n\n\t/* static info: appears to be fixed in current AWDL implementation */\n\ttlv->guard_time = 0;\n\ttlv->aw_period = htole16(state->sync.aw_period);\n\ttlv->aw_ext_length = htole16(state->sync.aw_period);\n\ttlv->aw_com_length = htole16(state->sync.aw_period);\n\ttlv->min_ext = state->sync.presence_mode - 1;\n\ttlv->max_ext_unicast = state->sync.presence_mode - 1;\n\ttlv->max_ext_multicast = state->sync.presence_mode - 1;\n\ttlv->max_ext_af = state->sync.presence_mode - 1;\n\n\ttlv->flags = htole16(0x1800); /* TODO: not sure what they do */\n\n\ttlv->reserved = 0;\n\n\t/* TODO: dynamic info needs to be adjusted during runtime */\n\ttlv->next_aw_channel = awdl_chan_num(state->channel.current,\n\t                                     state->channel.enc); /* TODO need to calculate this from current seq */\n\ttlv->next_aw_seq = htole16(awdl_sync_current_aw(now, &state->sync));\n\ttlv->ap_alignment = tlv->next_aw_seq; /* awdl_fill_sync_params(..) */\n\ttlv->tx_down_counter = htole16(awdl_sync_next_aw_tu(now, &state->sync));\n\ttlv->af_period = htole16(state->psf_interval);\n\ttlv->presence_mode = state->sync.presence_mode; /* always available, usually 4 */\n\ttlv->master_addr = state->election.master_addr;\n\ttlv->master_channel = awdl_chan_num(state->channel.master, state->channel.enc);\n\t/* lower bound is 0 */\n\tif (le16toh(tlv->aw_com_length) < (le16toh(tlv->aw_period) * tlv->presence_mode - le16toh(tlv->tx_down_counter)))\n\t\ttlv->remaining_aw_length = htole16(0);\n\telse\n\t\ttlv->remaining_aw_length = htole16(le16toh(tlv->aw_com_length) -\n\t\t                                   (le16toh(tlv->aw_period) * tlv->presence_mode - le16toh(tlv->tx_down_counter)));\n\n\tlen = sizeof(struct awdl_sync_params_tlv);\n\tlen += awdl_init_chanseq(buf + sizeof(struct awdl_sync_params_tlv), state);\n",
        new: "\tnow = g_tx_snap_us ? g_tx_snap_us : clock_time_us();\n\tg_tx_snap_us = 0;\n\n\ttlv->type = AWDL_SYNCHRONIZATON_PARAMETERS_TLV;\n\n\t/* static info: appears to be fixed in current AWDL implementation */\n\ttlv->guard_time = 0;\n\ttlv->aw_period = htole16(state->sync.aw_period);\n\ttlv->aw_ext_length = htole16(state->sync.aw_period);\n\ttlv->aw_com_length = htole16(state->sync.aw_period);\n\ttlv->min_ext = state->sync.presence_mode - 1;\n\ttlv->max_ext_unicast = state->sync.presence_mode - 1;\n\ttlv->max_ext_multicast = state->sync.presence_mode - 1;\n\ttlv->max_ext_af = state->sync.presence_mode - 1;\n\n\tint slave_5g = awdl_is_slave_5g(state);\n\tuint8_t own_chan = awdl_chan_num(state->channel.master, state->channel.enc);\n\ttlv->flags = htole16(slave_5g ? 0x1000 : 0x1800);\n\ttlv->reserved = 0;\n\n\ttlv->next_aw_channel = awdl_chan_num(state->channel.current, state->channel.enc);\n\tuint16_t cur_aw = awdl_sync_current_aw(now, &state->sync);\n\tuint16_t dc = awdl_sync_next_aw_tu(now, &state->sync);\n\ttlv->next_aw_seq = htole16(cur_aw);\n\ttlv->ap_alignment = slave_5g ? htole16(0) : tlv->next_aw_seq;\n\ttlv->tx_down_counter = htole16(dc);\n\ttlv->af_period = htole16(state->psf_interval);\n\ttlv->presence_mode = state->sync.presence_mode;\n\ttlv->master_addr = state->election.master_addr;\n\ttlv->master_channel = slave_5g ? 6u : own_chan;\n\tuint16_t rem = (uint16_t) (dc % state->sync.aw_period);\n\ttlv->remaining_aw_length = htole16(rem ? rem : state->sync.aw_period);\n\n\tlen = sizeof(struct awdl_sync_params_tlv);\n\tif (slave_5g) {\n\t\t/* Match Apple TLV4 legacy chanseq (enc=1: 0x2b06=ch6, 0x1d (ch+2)=5 GHz 40MHz centre). */\n\t\tstruct awdl_chanseq *cs = (struct awdl_chanseq *) (buf + len);\n\t\tcs->count = AWDL_CHANSEQ_LENGTH - 1;\n\t\tcs->encoding = AWDL_CHAN_ENC_LEGACY;\n\t\tcs->duplicate_count = 0;\n\t\tcs->step_count = 3;\n\t\tcs->fill_channel = htole16(0xffff);\n\t\tint off = (int) sizeof(struct awdl_chanseq);\n\t\tfor (int i = 0; i < AWDL_CHANSEQ_LENGTH; i++) {\n\t\t\tuint8_t *p = buf + len + off;\n\t\t\tif (i == 8) {\n\t\t\t\tp[0] = 0x2b;\n\t\t\t\tp[1] = 0x06;\n\t\t\t} else {\n\t\t\t\tp[0] = 0x1d;\n\t\t\t\tp[1] = (uint8_t) (own_chan + 2u);\n\t\t\t}\n\t\t\toff += 2;\n\t\t}\n\t\tlen += off;\n\t} else {\n\t\tlen += awdl_init_chanseq(buf + sizeof(struct awdl_sync_params_tlv), state);\n\t}\n",
        label: "owl tx.c TLV4 snapshot + non-zero rem + Slave Apple legacy chanseq",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/tx.c",
        marker: "state->country_code[0]",
        old: "\ttlv->country_code[0] = 'X';\n\ttlv->country_code[1] = '0';\n\ttlv->country_code[2] = 0;\n\n\tif (awdl_chan_num(state->channel.master, AWDL_CHAN_ENC_OPCLASS) == 6)\n\t\ttlv->social_channels = htole16(AWDL_SOCIAL_CHANNEL_6_BIT);\n\telse if (awdl_chan_num(state->channel.master, AWDL_CHAN_ENC_OPCLASS) == 44) {\n\t\ttlv->social_channels = htole16(AWDL_SOCIAL_CHANNEL_44_BIT);\n\t} else { // 149\n\t\ttlv->social_channels = htole16(AWDL_SOCIAL_CHANNEL_149_BIT);\n\t}\n",
        new: "\ttlv->country_code[0] = (state->country_code[0] >= 'A' && state->country_code[0] <= 'Z')\n\t\t? state->country_code[0] : 'U';\n\ttlv->country_code[1] = (state->country_code[1] >= 'A' && state->country_code[1] <= 'Z')\n\t\t? state->country_code[1] : 'S';\n\ttlv->country_code[2] = 0;\n\n\tif (awdl_is_slave_5g(state)) {\n\t\ttlv->social_channels = htole16(AWDL_SOCIAL_CHANNEL_6_BIT |\n\t\t                               AWDL_SOCIAL_CHANNEL_44_BIT |\n\t\t                               AWDL_SOCIAL_CHANNEL_149_BIT);\n\t} else if (awdl_chan_num(state->channel.master, AWDL_CHAN_ENC_OPCLASS) == 6) {\n\t\ttlv->social_channels = htole16(AWDL_SOCIAL_CHANNEL_6_BIT);\n\t} else if (awdl_chan_num(state->channel.master, AWDL_CHAN_ENC_OPCLASS) == 44) {\n\t\ttlv->social_channels = htole16(AWDL_SOCIAL_CHANNEL_44_BIT);\n\t} else { // 149\n\t\ttlv->social_channels = htole16(AWDL_SOCIAL_CHANNEL_149_BIT);\n\t}\n",
        label: "owl tx.c TLV12 peer-inherited country code and Slave social_channels 0x0007",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/daemon/core.c",
        marker: "Only Sync Master (height == 0) emits steady-state PSFs",
        old: "void awdl_send_psf(struct ev_loop *loop, ev_timer *handle, int revents) {\n\t(void) loop;\n\t(void) revents;\n\tawdl_send_action(handle->data, AWDL_ACTION_PSF);\n}\n",
        new: "void awdl_send_psf(struct ev_loop *loop, ev_timer *handle, int revents) {\n\t(void) loop;\n\t(void) revents;\n\tstruct daemon_state *state = handle->data;\n\t/* Only Sync Master (height == 0) emits steady-state PSFs; Slave stays silent\n\t * except during a short 2.5 s discovery burst right after hot MAC rotation. */\n\tif (state->awdl_state.election.height > 0 && clock_time_us() >= g_psf_burst_until_us)\n\t\treturn;\n\tawdl_send_action(state, AWDL_ACTION_PSF);\n}\n",
        label: "owl core.c suppress Slave PSF except during post-rotation burst",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/daemon/core.c",
        marker: "uint64_t mif_offset = awdl_state->sync.aw_period / 2;",
        old: "\t/* schedule next in the middle of EAW */\n\tev_timer_rearm(loop, timer, usec_to_sec(next_aw + ieee80211_tu_to_usec(eaw_len / 2)));\n",
        new: "\t/* Schedule MIF at +8 TU (half AW) into AW#0 (dc=56, rem=8), 24 ms clear of\n\t * Apple's MIF at dc=31..33 to reduce collision and sync jitter. */\n\tuint64_t mif_offset = awdl_state->sync.aw_period / 2;\n\tif (mif_offset == 0)\n\t\tmif_offset = eaw_len / 2;\n\tev_timer_rearm(loop, timer, usec_to_sec(next_aw + ieee80211_tu_to_usec(mif_offset)));\n",
        label: "owl core.c MIF phase at +8 TU (dc=56)",
    },
    AwdlOp::StageHelpers,
    AwdlOp::Patch {
        rel: "awdl/win/host_if.h",
        marker: "host_if_set_address",
        old: "/* Removes the adapter again. */\nvoid host_if_close(struct host_if *host);\n",
        new: "/* Atomically swaps the adapter's sole IPv6 link-local address in place\n * (creates new preferred address before removing old). Returns 0 on success. */\nint host_if_set_address(struct host_if *host, const uint8_t address[16]);\n/* Removes the adapter again. */\nvoid host_if_close(struct host_if *host);\n",
        label: "host_if.h host_if_set_address declaration",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "CRITICAL_SECTION address_lock;",
        old: "\tNET_LUID luid;\n\tIN6_ADDR address;\n\tHANDLE address_watch;\n};\n",
        new: "\tNET_LUID luid;\n\tCRITICAL_SECTION address_lock;\n\tint lock_init;\n\tIN6_ADDR address;\n\tIN6_ADDR pending_address;\n\tint has_pending;\n\tHANDLE address_watch;\n};\n",
        label: "host_if.c address_lock and pending_address fields",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "int host_if_set_address(struct host_if *host, const uint8_t address[16])",
        old: "static void remove_other_link_local(const struct host_if *host) {\n\tMIB_UNICASTIPADDRESS_TABLE *table;\n\tif (GetUnicastIpAddressTable(AF_INET6, &table) != NO_ERROR)\n\t\treturn;\n\tfor (ULONG i = 0; i < table->NumEntries; i++) {\n\t\tMIB_UNICASTIPADDRESS_ROW *row = &table->Table[i];\n\t\tconst IN6_ADDR *address = &row->Address.Ipv6.sin6_addr;\n\t\tif (row->InterfaceLuid.Value == host->luid.Value &&\n\t\t    IN6_IS_ADDR_LINKLOCAL(address) && !IN6_ADDR_EQUAL(address, &host->address))\n\t\t\tDeleteUnicastIpAddressEntry(row);\n\t}\n\tFreeMibTable(table);\n}\n",
        new: "static int is_in6_linklocal(const IN6_ADDR *a) {\n\treturn a->s6_bytes[0] == 0xfe && (a->s6_bytes[1] & 0xc0u) == 0x80u;\n}\n\nstatic int in6_equal(const IN6_ADDR *a, const IN6_ADDR *b) {\n\treturn memcmp(a->s6_bytes, b->s6_bytes, 16) == 0;\n}\n\nstatic void remove_other_link_local(struct host_if *host) {\n\tMIB_UNICASTIPADDRESS_TABLE *table;\n\tif (GetUnicastIpAddressTable(AF_INET6, &table) != NO_ERROR)\n\t\treturn;\n\t/* Snapshot allowed addresses AFTER enumerating the table: because\n\t * host_if_set_address publishes pending_address under address_lock BEFORE\n\t * CreateUnicastIpAddressEntry, any newly created address visible in `table`\n\t * is guaranteed to match `keep` or `pending` (eliminates TOCTOU deletion). */\n\tIN6_ADDR keep, pending;\n\tint has_pending;\n\tEnterCriticalSection(&host->address_lock);\n\tkeep = host->address;\n\tpending = host->pending_address;\n\thas_pending = host->has_pending;\n\tLeaveCriticalSection(&host->address_lock);\n\n\tfor (ULONG i = 0; i < table->NumEntries; i++) {\n\t\tMIB_UNICASTIPADDRESS_ROW *row = &table->Table[i];\n\t\tconst IN6_ADDR *address = &row->Address.Ipv6.sin6_addr;\n\t\tif (row->InterfaceLuid.Value == host->luid.Value &&\n\t\t    is_in6_linklocal(address) && !in6_equal(address, &keep) &&\n\t\t    !(has_pending && in6_equal(address, &pending)))\n\t\t\tDeleteUnicastIpAddressEntry(row);\n\t}\n\tFreeMibTable(table);\n}\n\nint host_if_set_address(struct host_if *host, const uint8_t address[16]) {\n\tif (!host)\n\t\treturn -1;\n\tIN6_ADDR next;\n\tmemcpy(&next, address, sizeof(next));\n\n\tEnterCriticalSection(&host->address_lock);\n\tif (in6_equal(&host->address, &next)) {\n\t\tLeaveCriticalSection(&host->address_lock);\n\t\treturn 0;\n\t}\n\thost->pending_address = next;\n\thost->has_pending = 1;\n\tLeaveCriticalSection(&host->address_lock);\n\n\tMIB_UNICASTIPADDRESS_ROW row;\n\tInitializeUnicastIpAddressEntry(&row);\n\trow.InterfaceLuid = host->luid;\n\trow.Address.Ipv6.sin6_family = AF_INET6;\n\trow.Address.Ipv6.sin6_addr = next;\n\trow.OnLinkPrefixLength = LINK_LOCAL_PREFIX_BITS;\n\trow.DadState = IpDadStatePreferred;\n\tDWORD error = CreateUnicastIpAddressEntry(&row);\n\tif (error != NO_ERROR && error != ERROR_OBJECT_ALREADY_EXISTS) {\n\t\tEnterCriticalSection(&host->address_lock);\n\t\thost->has_pending = 0;\n\t\tLeaveCriticalSection(&host->address_lock);\n\t\tfprintf(stderr, \"awdl0 IPv6 rotate CreateUnicastIpAddressEntry failed (error %lu)\\n\",\n\t\t\terror);\n\t\treturn -1;\n\t}\n\n\tEnterCriticalSection(&host->address_lock);\n\thost->address = next;\n\thost->has_pending = 0;\n\tLeaveCriticalSection(&host->address_lock);\n\n\tremove_other_link_local(host);\n\treturn 0;\n}\n",
        label: "host_if.c thread-safe remove_other_link_local and host_if_set_address",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "row->InterfaceLuid.Value != host->luid.Value",
        old: "static VOID CALLBACK on_address_change(PVOID context, PMIB_UNICASTIPADDRESS_ROW row,\n\t\t\t\t       MIB_NOTIFICATION_TYPE type) {\n\t(void) row;\n\tif (type != MibDeleteInstance)\n\t\tremove_other_link_local(context);\n}\n",
        new: "static VOID CALLBACK on_address_change(PVOID context, PMIB_UNICASTIPADDRESS_ROW row,\n\t\t\t\t       MIB_NOTIFICATION_TYPE type) {\n\tstruct host_if *host = context;\n\tif (row && row->InterfaceLuid.Value != host->luid.Value)\n\t\treturn;\n\tif (type != MibDeleteInstance)\n\t\tremove_other_link_local(host);\n}\n",
        label: "host_if.c filter unrelated NIC notifications in on_address_change",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "InitializeCriticalSection(&host->address_lock);",
        old: "\tif (!host)\n\t\treturn fail(host, error, error_len, \"out of memory\", ERROR_OUTOFMEMORY);\n\tmemcpy(&host->address, address, sizeof(host->address));\n",
        new: "\tif (!host)\n\t\treturn fail(host, error, error_len, \"out of memory\", ERROR_OUTOFMEMORY);\n\tInitializeCriticalSection(&host->address_lock);\n\thost->lock_init = 1;\n\tmemcpy(&host->address, address, sizeof(host->address));\n",
        label: "host_if.c init address_lock",
    },
    AwdlOp::Patch {
        rel: "awdl/win/host_if.c",
        marker: "DeleteCriticalSection(&host->address_lock);",
        old: "\tif (host->dll)\n\t\tFreeLibrary(host->dll);\n\tfree(host);\n",
        new: "\tif (host->dll)\n\t\tFreeLibrary(host->dll);\n\tif (host->lock_init)\n\t\tDeleteCriticalSection(&host->address_lock);\n\tfree(host);\n",
        label: "host_if.c delete address_lock after CancelMibChangeNotify2",
    },
    AwdlOp::Patch {
        rel: "awdl/win/win_internal.h",
        marker: "winawdl_rotate_host_and_radio",
        old: "unsigned long long winawdl_unicast_rx(void);\n",
        new: "unsigned long long winawdl_unicast_rx(void);\nstruct io_state;\nstruct ether_addr;\n/* Hot-rotates radio MAC + Wintun IPv6 in place (zero adapter/radio restart). */\nint winawdl_rotate_host_and_radio(struct io_state *io, struct ether_addr *new_mac);\n/* Enables (default 1) or disables (-R) automatic black-hole MAC rotation. */\nvoid winawdl_set_bh_rotation(int enable);\nint winawdl_bh_rotation_enabled(void);\n",
        label: "win_internal.h hot MAC rotation & watchdog toggle declarations",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "winawdl_rotate_host_and_radio(struct io_state *io",
        old: "/* The address the service asked for, or a random one. */\nstatic int choose_ether_addr(struct ether_addr *addr) {\n\tif (fixed_ether_addr_set) {\n\t\t*addr = fixed_ether_addr;\n\t\treturn 0;\n\t}\n\treturn random_ether_addr(addr);\n}\n",
        new: "/* The address the service asked for, or a random one. */\nstatic int choose_ether_addr(struct ether_addr *addr) {\n\tif (fixed_ether_addr_set) {\n\t\t*addr = fixed_ether_addr;\n\t\treturn 0;\n\t}\n\treturn random_ether_addr(addr);\n}\n\nstatic int bh_rotation_enabled = 1;\nstatic int has_cur_ip6;\nstatic uint8_t cur_ip6[16];\n\nvoid winawdl_set_bh_rotation(int enable) {\n\tbh_rotation_enabled = enable ? 1 : 0;\n}\n\nint winawdl_bh_rotation_enabled(void) {\n\treturn bh_rotation_enabled;\n}\n\nint winawdl_rotate_host_and_radio(struct io_state *io, struct ether_addr *new_mac) {\n\tif (!io || !wlan.radio || !new_mac)\n\t\treturn -EINVAL;\n\tstruct ether_addr old_mac = io->if_ether_addr;\n\tstruct ether_addr cand;\n\tint got = 0;\n\tfor (int tries = 0; tries < 4; tries++) {\n\t\tif (random_ether_addr(&cand) < 0)\n\t\t\treturn -EIO;\n\t\tif (memcmp(&cand, &old_mac, sizeof(cand)) != 0) {\n\t\t\tgot = 1;\n\t\t\tbreak;\n\t\t}\n\t}\n\tif (!got)\n\t\treturn -EIO;\n\n\t/* 1. Update radio MAC first (resets radio HW MAC/BA/retry state in place). */\n\tif (radio_client_send(wlan.radio, RADIO_LINK_SET_ADDRESS,\n\t\t\t      cand.ether_addr_octet, ETHER_ADDR_LEN) < 0)\n\t\treturn -EIO;\n\n\t/* 2. Swap Wintun IPv6 link-local in place (gives radio pipe time to apply). */\n\tstruct in6_addr new_in6;\n\trfc4291_addr(&cand, &new_in6);\n\tif (host && host_if_set_address(host, new_in6.s6_addr) < 0) {\n\t\t/* Roll back radio MAC if Windows IP Helper rejected the new IPv6. */\n\t\tradio_client_send(wlan.radio, RADIO_LINK_SET_ADDRESS,\n\t\t\t\t  old_mac.ether_addr_octet, ETHER_ADDR_LEN);\n\t\treturn -EIO;\n\t}\n\n\t/* 3. Drop half-merged segments for the retired IPv6 & update allowlist. */\n\tmemset(&merge, 0, sizeof(merge));\n\tmemcpy(cur_ip6, new_in6.s6_addr, sizeof(cur_ip6));\n\thas_cur_ip6 = 1;\n\tio->if_ether_addr = cand;\n\t*new_mac = cand;\n\treturn 0;\n}\n",
        label: "io_win.c winawdl_rotate_host_and_radio implementation",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "memcpy(cur_ip6, address.s6_addr, sizeof(cur_ip6));",
        old: "\tif (!host) {\n\t\tlog_warn(\"no host interface, AWDL data will be dropped: %s\", error);\n\t\treturn;\n\t}\n\tstate->host_fd = ev_win_fd_for_handle(host_if_read_event(host));\n",
        new: "\tif (!host) {\n\t\tlog_warn(\"no host interface, AWDL data will be dropped: %s\", error);\n\t\treturn;\n\t}\n\tmemcpy(cur_ip6, address.s6_addr, sizeof(cur_ip6));\n\thas_cur_ip6 = 1;\n\tstate->host_fd = ev_win_fd_for_handle(host_if_read_event(host));\n",
        label: "io_win.c record initial cur_ip6 allowlist",
    },
    AwdlOp::Patch {
        rel: "awdl/win/io_win.c",
        marker: "if (has_cur_ip6 && packet_len >= 40 && packet[8] == 0xfe && packet[9] == 0x80 &&",
        old: "\t\tint packet_len = host_if_read(host, packet);\n\t\tif (packet_len == 0)\n\t\t\treturn -EWOULDBLOCK;\n\t\tint frame_len = host_frame_from_ip6(\n",
        new: "\t\tint packet_len = host_if_read(host, packet);\n\t\tif (packet_len == 0)\n\t\t\treturn -EWOULDBLOCK;\n\t\t/* Drop lingering packets from any retired or auto-assigned link-local IPv6. */\n\t\tif (has_cur_ip6 && packet_len >= 40 && packet[8] == 0xfe && packet[9] == 0x80 &&\n\t\t    memcmp(packet + 8, cur_ip6, 16) != 0)\n\t\t\tcontinue;\n\t\tint frame_len = host_frame_from_ip6(\n",
        label: "io_win.c drop stale packets from non-current link-local IPv6",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/peers.h",
        marker: "signed char last_rssi;",
        old: "\tuint8_t version;\n\tuint8_t devclass;\n",
        new: "\tuint8_t version;\n\tuint8_t devclass;\n\tsigned char last_rssi;\n",
        label: "owl peers.h record latest Action-frame RSSI per peer for black-hole watchdog",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/peers.c",
        marker: "peer->last_rssi = 0;",
        old: "\tpeer->devclass = 0;\n\tpeer->version = 0;\n",
        new: "\tpeer->devclass = 0;\n\tpeer->version = 0;\n\tpeer->last_rssi = 0;\n",
        label: "owl peers.c zero-initialize last_rssi in awdl_peer_new",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/src/rx.c",
        marker: "peer->last_rssi = rssi;",
        old: "\tlog_trace(\"awdl_action: receive %s from %s (rssi %d)\", awdl_frame_as_str(subtype), ether_ntoa(&peer->addr), rssi);\n",
        new: "\tpeer->last_rssi = rssi;\n\tlog_trace(\"awdl_action: receive %s from %s (rssi %d)\", awdl_frame_as_str(subtype), ether_ntoa(&peer->addr), rssi);\n",
        label: "owl rx.c store latest Action-frame RSSI on peer",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/daemon/core.c",
        marker: "#include \"bh_watchdog.h\"",
        old: "#include \"schedule.h\"\n",
        new: "#include \"schedule.h\"\n#include \"bh_watchdog.h\"\n#include \"win_internal.h\"\n",
        label: "owl core.c include bh_watchdog.h and win_internal.h",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/daemon/core.c",
        marker: "static struct bh_watchdog g_bh_wd;",
        old: "#define POLL_NEW_UNICAST 0x1\n#define POLL_NEW_MULTICAST 0x2\n",
        new: "#define POLL_NEW_UNICAST 0x1\n#define POLL_NEW_MULTICAST 0x2\n\nstatic struct bh_watchdog g_bh_wd;\nstatic uint64_t g_psf_burst_until_us;\n\nstatic void awdl_check_blackhole(struct daemon_state *state, const struct awdl_peer *peer,\n\t\t\t\t uint64_t now) {\n\tif (!bh_watchdog_on_tx(&g_bh_wd, peer->addr.ether_addr_octet, now, peer->last_update,\n\t\t\t       (int) peer->last_rssi))\n\t\treturn;\n\tstruct ether_addr old_mac = state->io.if_ether_addr;\n\tstruct ether_addr new_mac;\n\tif (winawdl_rotate_host_and_radio(&state->io, &new_mac) < 0) {\n\t\tlog_warn(\"unicast black hole detected, but hot MAC rotation failed; backing off 5 s\");\n\t\tbh_watchdog_note_failed(&g_bh_wd, now);\n\t\treturn;\n\t}\n\tstate->awdl_state.self_address = new_mac;\n\tstate->awdl_state.election.self_addr = new_mac;\n\tif (state->awdl_state.election.height == 0) {\n\t\tstate->awdl_state.election.master_addr = new_mac;\n\t\tstate->awdl_state.election.sync_addr = new_mac;\n\t}\n\tstate->awdl_state.sequence_number = 0;\n\tstate->ieee80211_state.sequence_number = 0;\n\t/* Discard queued multicast frames stamped with the retired MAC. */\n\twhile (!circular_buf_empty(state->tx_queue_multicast)) {\n\t\tvoid *stale = NULL;\n\t\tif (circular_buf_get(state->tx_queue_multicast, &stale, 0) == 0 && stale)\n\t\t\tbuf_free((struct buf *) stale);\n\t}\n\tbh_watchdog_note_rotated(&g_bh_wd, now);\n\tchar old_s[18], new_s[18], peer_s[18];\n\tsnprintf(old_s, sizeof(old_s), \"%s\", ether_ntoa(&old_mac));\n\tsnprintf(new_s, sizeof(new_s), \"%s\", ether_ntoa(&new_mac));\n\tsnprintf(peer_s, sizeof(peer_s), \"%s\", ether_ntoa(&peer->addr));\n\tlog_warn(\"unicast black hole detected (%u unanswered tx over %llu ms while peer %s active, rssi=%d); \"\n\t\t \"rotated AWDL MAC %s -> %s (rotation #%u)\",\n\t\t g_bh_wd.trigger_tx, (unsigned long long) (g_bh_wd.trigger_elapsed_us / 1000ULL),\n\t\t peer_s, (int) peer->last_rssi, old_s, new_s, g_bh_wd.rotate_count);\n\t/* Briefly emit PSFs for 2.5 s alongside MIFs so an idle peer (present=3/16)\n\t * executes PEER_ADD(new_mac) promptly instead of waiting 10-18 s on MIF alone. */\n\tg_psf_burst_until_us = now + 2500000ULL;\n\tif (awdl_chan_num(state->awdl_state.channel.current, state->awdl_state.channel.enc) > 0) {\n\t\tawdl_send_action(state, AWDL_ACTION_PSF);\n\t\tawdl_send_action(state, AWDL_ACTION_MIF);\n\t}\n}\n",
        label: "owl core.c awdl_check_blackhole hot MAC rotation handler",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/daemon/core.c",
        marker: "bh_watchdog_on_rx(&g_bh_wd, clock_time_us());",
        old: "\tfor (struct buf **packet = packets; packet < data.next; packet++) {\n\t\tif (result == RX_OK)\n\t\t\thost_send(&state->io, buf_data(*packet), buf_len(*packet));\n\t\tbuf_free(*packet);\n\t}\n",
        new: "\tfor (struct buf **packet = packets; packet < data.next; packet++) {\n\t\tif (result == RX_OK) {\n\t\t\tif (buf_len(*packet) >= ETHER_LENGTH &&\n\t\t\t    memcmp(buf_data(*packet), state->awdl_state.self_address.ether_addr_octet,\n\t\t\t           ETHER_ADDR_LEN) == 0) {\n\t\t\t\tg_psf_burst_until_us = 0;\n\t\t\t\tbh_watchdog_on_rx(&g_bh_wd, clock_time_us());\n\t\t\t}\n\t\t\thost_send(&state->io, buf_data(*packet), buf_len(*packet));\n\t\t}\n\t\tbuf_free(*packet);\n\t}\n",
        label: "owl core.c reset black-hole watchdog on over-the-air unicast RX addressed to self",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/daemon/core.c",
        marker: "bh_watchdog_eth_expects_reply(",
        old: "\t\t\t\tawdl_send_data(state->next, &state->io, &state->awdl_state, &state->ieee80211_state);\n\t\t\t\tbuf_free(state->next);\n\t\t\t\tstate->next = NULL;\n\t\t\t\tstate->awdl_state.stats.tx_data_unicast++;\n",
        new: "\t\t\t\tint expect_reply = bh_watchdog_eth_expects_reply(buf_data(state->next), buf_len(state->next));\n\t\t\t\tint tx_rc = awdl_send_data(state->next, &state->io, &state->awdl_state, &state->ieee80211_state);\n\t\t\t\tbuf_free(state->next);\n\t\t\t\tstate->next = NULL;\n\t\t\t\tstate->awdl_state.stats.tx_data_unicast++;\n\t\t\t\tif (expect_reply && tx_rc == TX_OK)\n\t\t\t\t\tawdl_check_blackhole(state, peer, now);\n",
        label: "owl core.c run black-hole watchdog on reply-expecting unicast TX (TCP / ICMPv6 Echo)",
    },
    AwdlOp::Patch {
        rel: "upstream/owl/daemon/core.c",
        marker: "bh_watchdog_init(&g_bh_wd, winawdl_bh_rotation_enabled());",
        old: "\tstate->next = NULL;\n\tstate->tx_queue_multicast = circular_buf_init(16);\n",
        new: "\tbh_watchdog_init(&g_bh_wd, winawdl_bh_rotation_enabled());\n\tg_psf_burst_until_us = 0;\n\tstate->next = NULL;\n\tstate->tx_queue_multicast = circular_buf_init(16);\n",
        label: "owl core.c init bh_watchdog in awdl_init",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "getopt(argc, argv, \"a:c:nrs:lj:HM:Rv\")",
        old: "\twhile ((option = getopt(argc, argv, \"a:c:nrs:lj:HM:v\")) != -1) {\n",
        new: "\twhile ((option = getopt(argc, argv, \"a:c:nrs:lj:HM:Rv\")) != -1) {\n",
        label: "main.c getopt -R (disable auto MAC rotation)",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "option == 'R'",
        old: "\t\t} else if (option == 'M') {\n\t\t\thost_mtu = (unsigned long) atoi(optarg);\n\t\t\thost_if_set_mtu(host_mtu);\n\t\t} else if (option == 'a') {\n",
        new: "\t\t} else if (option == 'M') {\n\t\t\thost_mtu = (unsigned long) atoi(optarg);\n\t\t\thost_if_set_mtu(host_mtu);\n\t\t} else if (option == 'R') {\n\t\t\twinawdl_set_bh_rotation(0);\n\t\t} else if (option == 'a') {\n",
        label: "main.c handle -R flag",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "[-R]",
        old: "\t\t\t\t\"usage: %s [-c 6|44|149] [-a mac] [-n] [-r] [-s 1|2] [-l] [-j us] [-v] \"\n",
        new: "\t\t\t\t\"usage: %s [-c 6|44|149] [-a mac] [-H] [-M mtu] [-R] [-n] [-r] \"\n\t\t\t\t\"[-s 1|2] [-l] [-j us] [-v] \"\n",
        label: "main.c usage -R",
    },
    AwdlOp::Patch {
        rel: "awdl/win/main.c",
        marker: "automatic black-hole MAC rotation disabled (-R)",
        old: "\tif (enable_he || host_mtu != 1450)\n\t\tlog_info(\"experimental high-throughput: HE80=%d, MTU=%lu\", enable_he, host_mtu);\n",
        new: "\tif (enable_he || host_mtu != 1450)\n\t\tlog_info(\"experimental high-throughput: HE80=%d, MTU=%lu\", enable_he, host_mtu);\n\tif (!winawdl_bh_rotation_enabled())\n\t\tlog_info(\"automatic black-hole MAC rotation disabled (-R)\");\n",
        label: "main.c log when -R disables rotation",
    },
    AwdlOp::Patch {
        rel: "awdl/CMakeLists.txt",
        marker: "bh_watchdog_test",
        old: "add_executable(redact_test tests/redact_test.c win/redact.c)\ntarget_include_directories(redact_test PRIVATE win)\ntarget_compile_options(redact_test PRIVATE -Wall -Wextra -Werror)\ntarget_link_options(redact_test PRIVATE -static)\n",
        new: "add_executable(redact_test tests/redact_test.c win/redact.c)\ntarget_include_directories(redact_test PRIVATE win)\ntarget_compile_options(redact_test PRIVATE -Wall -Wextra -Werror)\ntarget_link_options(redact_test PRIVATE -static)\n\nadd_executable(bh_watchdog_test tests/bh_watchdog_test.c)\ntarget_include_directories(bh_watchdog_test PRIVATE win)\ntarget_compile_options(bh_watchdog_test PRIVATE -Wall -Wextra -Werror)\ntarget_link_options(bh_watchdog_test PRIVATE -static)\n\nadd_executable(slave_frame_test tests/slave_frame_test.c compat/ether.c)\ntarget_compile_options(slave_frame_test PRIVATE -Wall -Wextra -Werror)\ntarget_link_libraries(slave_frame_test PRIVATE awdl)\ntarget_link_options(slave_frame_test PRIVATE -static)\n",
        label: "CMakeLists.txt add bh_watchdog_test and slave_frame_test",
    },
];

pub fn run(winawdl_root: &Path, repo_root: &Path) -> Result<()> {
    let helpers = repo_root.join("scripts").join("awdl");
    for op in OPS {
        match op {
            AwdlOp::StageHelpers => {
                let copies = [
                    ("bh_watchdog.h", winawdl_root.join("awdl/win/bh_watchdog.h")),
                    ("bh_watchdog_test.c", winawdl_root.join("awdl/tests/bh_watchdog_test.c")),
                    ("slave_frame_test.c", winawdl_root.join("awdl/tests/slave_frame_test.c")),
                ];
                for (src_name, dst) in copies {
                    let src = helpers.join(src_name);
                    if let Some(parent) = dst.parent() {
                        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                    }
                    let bytes = fs::read(&src).map_err(|e| format!("{}: {e}", src.display()))?;
                    fs::write(&dst, bytes).map_err(|e| format!("{}: {e}", dst.display()))?;
                }
                println!("bh_watchdog.h + bh_watchdog_test.c + slave_frame_test.c: staged");
            }
            AwdlOp::Patch { rel, marker, old, new, label } => {
                let path = winawdl_root.join(rel);
                patch_once(&path, marker, old, new, label, "patch-awdl")?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn awdl_ops_table_is_complete_and_well_formed() {
        let patches = OPS.iter().filter(|o| matches!(o, AwdlOp::Patch { .. })).count();
        let stages = OPS.iter().filter(|o| matches!(o, AwdlOp::StageHelpers)).count();
        assert_eq!(stages, 1);
        assert!(patches >= 45, "unexpected patch count: {patches}");
        for op in OPS {
            if let AwdlOp::Patch { marker, old, new, label, .. } = op {
                assert!(!marker.is_empty(), "empty marker for {label}");
                assert!(!old.is_empty(), "empty old for {label}");
                assert!(new.contains(marker), "replacement for {label} missing marker {marker}");
            }
        }
    }
}
