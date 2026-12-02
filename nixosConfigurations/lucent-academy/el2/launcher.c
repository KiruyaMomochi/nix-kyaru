/* SPDX-License-Identifier: MIT
 * Entry-scoped EL2 preparation. No menu, config files or load options.
 * Use firmware LoadImage with complete on-disk paths, never buffer loading.
 */
#include <efi.h>
#include "launcher-config.h"

_Static_assert(sizeof(UINTN) == 8 && sizeof(CHAR16) == 2, "UEFI ABI width mismatch");
/* gnu-efi's HARDDRIVE_DEVICE_PATH is a native, unpacked structure (48 bytes).
 * The wire node is 42 bytes. Parse bytes rather than casting/sizeof that type. */
#define HD_NODE_SIZE 42
_Static_assert(SIZE_OF_FILEPATH_DEVICE_PATH == 4, "UEFI filepath layout mismatch");

static EFI_SYSTEM_TABLE *st;
static EFI_BOOT_SERVICES *bs;
static EFI_HANDLE parent;
static EFI_GUID loaded_guid = EFI_LOADED_IMAGE_PROTOCOL_GUID;
static EFI_GUID dp_guid = EFI_DEVICE_PATH_PROTOCOL_GUID;
static EFI_GUID fs_guid = EFI_SIMPLE_FILE_SYSTEM_PROTOCOL_GUID;
static EFI_GUID global_guid = EFI_GLOBAL_VARIABLE;
static EFI_GUID acpi20_guid = ACPI_20_TABLE_GUID;
static EFI_GUID file_info_guid = EFI_FILE_INFO_ID;
static const EFI_GUID boot_partuuid = BOOT_PARTUUID;
/* Keep an absolute data reference so PE carries a relocation directory even
 * when LLVM otherwise emits only PC-relative AArch64 instructions. */
static CHAR16 * volatile banner = L"Entry-scoped EL2 launcher\r\n";
static EFI_TEXT_OUTPUT_STRING orig_output_string;
static EFI_TEXT_CLEAR_SCREEN orig_clear_screen;
static EFI_TEXT_ENABLE_CURSOR orig_enable_cursor;
static BOOLEAN conout_muted;

static EFI_STATUS EFIAPI noop_output_string(SIMPLE_TEXT_OUTPUT_INTERFACE *out, CHAR16 *text) {
    (void)out;
    (void)text;
    return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI noop_clear_screen(SIMPLE_TEXT_OUTPUT_INTERFACE *out) {
    (void)out;
    return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI noop_enable_cursor(SIMPLE_TEXT_OUTPUT_INTERFACE *out, BOOLEAN enable) {
    (void)out;
    (void)enable;
    return EFI_SUCCESS;
}

static void mute_conout(void) {
    if (!st || !st->ConOut || conout_muted) return;
    orig_output_string = st->ConOut->OutputString;
    orig_clear_screen = st->ConOut->ClearScreen;
    orig_enable_cursor = st->ConOut->EnableCursor;
    if (st->ConOut->OutputString) st->ConOut->OutputString = noop_output_string;
    if (st->ConOut->ClearScreen) st->ConOut->ClearScreen = noop_clear_screen;
    if (st->ConOut->EnableCursor) st->ConOut->EnableCursor = noop_enable_cursor;
    conout_muted = TRUE;
}

static void restore_conout(void) {
    if (!st || !st->ConOut || !conout_muted) return;
    st->ConOut->OutputString = orig_output_string;
    st->ConOut->ClearScreen = orig_clear_screen;
    st->ConOut->EnableCursor = orig_enable_cursor;
    conout_muted = FALSE;
}

static void copy_bytes(void *to, const void *from, UINTN n) {
    volatile UINT8 *d = to;
    const volatile UINT8 *s = from;
    while (n--) *d++ = *s++;
}

static BOOLEAN same_bytes(const void *a, const void *b, UINTN n) {
    const UINT8 *x = a, *y = b;
    while (n--) if (*x++ != *y++) return FALSE;
    return TRUE;
}

static void say(CHAR16 *text) {
    if (st->ConOut) st->ConOut->OutputString(st->ConOut, text);
}

static void hex_status(EFI_STATUS status) {
    CHAR16 buf[19] = L"0x0000000000000000";
    CHAR16 *digits = L"0123456789abcdef";
    for (UINTN i = 0; i < 16; i++) {
        buf[17 - i] = digits[status & 15];
        status >>= 4;
    }
    say(buf);
}

static EFI_NORETURN void stop(CHAR16 *where, EFI_STATUS status) {
    /* A returning child might have armed the firmware watchdog again. */
    bs->SetWatchdogTimer(0, 0, 0, NULL);
    restore_conout();
    if (st->ConOut && st->ConOut->EnableCursor) st->ConOut->EnableCursor(st->ConOut, TRUE);
    say(L"\r\nEL2 launcher STOP: "); say(where); say(L" (");
    hex_status(status); say(L")\r\nReset the machine before choosing another entry.\r\n");
#ifdef LAUNCHER_TEST
    launcher_test_stop(where, status);
#else
    /* Do not return/Exit/Unload: driver hooks may already be installed.
     * Keep firmware timers running, but disable its boot watchdog.
     */
    for (;;) bs->Stall(1000000);
#endif
}

static void require_ok(EFI_STATUS status, CHAR16 *where) {
    /* Warnings are not accepted as a successful preparation either. */
    if (status != EFI_SUCCESS) stop(where, status);
}

static void require_secure_boot(void) {
    UINT8 secure = 0, setup = 1;
    UINTN n = sizeof secure;
    require_ok(st->RuntimeServices->GetVariable(L"SecureBoot", &global_guid,
                                               NULL, &n, &secure), L"read SecureBoot");
    if (n != 1 || secure != 1) stop(L"Secure Boot is not active", EFI_SECURITY_VIOLATION);
    n = sizeof setup;
    require_ok(st->RuntimeServices->GetVariable(L"SetupMode", &global_guid,
                                               NULL, &n, &setup), L"read SetupMode");
    if (n != 1 || setup != 0) stop(L"firmware is in Setup Mode", EFI_SECURITY_VIOLATION);
}

/* Bound traversal even if a protocol exposes a malformed device path. */
static EFI_STATUS path_size(EFI_DEVICE_PATH *dp, UINTN *size) {
    UINTN offset = 0;
    while (offset < 65536) {
        EFI_DEVICE_PATH *node = (EFI_DEVICE_PATH *)((UINT8 *)dp + offset);
        UINTN len = DevicePathNodeLength(node);
        if (len < sizeof *node || len > 65536 - offset) return EFI_COMPROMISED_DATA;
        if (IsDevicePathEndType(node)) {
            if (!IsDevicePathEnd(node) || len != sizeof *node) return EFI_UNSUPPORTED;
            *size = offset + len;
            return EFI_SUCCESS;
        }
        offset += len;
    }
    return EFI_COMPROMISED_DATA;
}

static BOOLEAN has_partuuid(EFI_DEVICE_PATH *dp) {
    UINTN total;
    if (path_size(dp, &total) != EFI_SUCCESS) return FALSE;
    EFI_DEVICE_PATH *last_hd = NULL;
    for (UINTN offset = 0; offset < total - sizeof *dp;) {
        EFI_DEVICE_PATH *node = (EFI_DEVICE_PATH *)((UINT8 *)dp + offset);
        UINTN len = DevicePathNodeLength(node);
        if (DevicePathType(node) == MEDIA_DEVICE_PATH &&
            node->SubType == MEDIA_HARDDRIVE_DP) {
            if (len != HD_NODE_SIZE) return FALSE;
            last_hd = node;
        }
        offset += len;
    }
    if (!last_hd) return FALSE;
    const UINT8 *hd = (const UINT8 *)last_hd;
    return hd[40] == MBR_TYPE_EFI_PARTITION_TABLE_HEADER &&
           hd[41] == SIGNATURE_TYPE_GUID &&
           same_bytes(hd + 24, &boot_partuuid, sizeof boot_partuuid);
}

static EFI_HANDLE find_boot(void) {
    EFI_HANDLE *handles = NULL, found = NULL;
    UINTN count = 0;
    require_ok(bs->LocateHandleBuffer(ByProtocol, &fs_guid, NULL, &count, &handles),
               L"enumerate filesystems");
    for (UINTN i = 0; i < count; i++) {
        EFI_DEVICE_PATH *dp = NULL;
        EFI_STATUS status = bs->HandleProtocol(handles[i], &dp_guid, (void **)&dp);
        if (status != EFI_SUCCESS || !dp || !has_partuuid(dp)) continue;
        if (found) stop(L"duplicate XBOOTLDR PARTUUID", EFI_SECURITY_VIOLATION);
        found = handles[i];
    }
    require_ok(bs->FreePool(handles), L"free filesystem handles");
    if (!found) stop(L"XBOOTLDR PARTUUID not found", EFI_NOT_FOUND);
    return found;
}

static EFI_DEVICE_PATH *file_path(EFI_HANDLE volume, CHAR16 *path) {
    EFI_DEVICE_PATH *base = NULL, *result;
    UINTN base_size, chars = 0;
    require_ok(bs->HandleProtocol(volume, &dp_guid, (void **)&base), L"get volume device path");
    if (!base) stop(L"null volume device path", EFI_NOT_FOUND);
    require_ok(path_size(base, &base_size), L"validate volume device path");
    while (path[chars]) chars++;
    UINTN file_size = SIZE_OF_FILEPATH_DEVICE_PATH + (chars + 1) * sizeof(CHAR16);
    if (file_size > 65535) stop(L"file path too long", EFI_BAD_BUFFER_SIZE);
    UINTN prefix = base_size - sizeof(EFI_DEVICE_PATH);
    require_ok(bs->AllocatePool(EfiBootServicesData, prefix + file_size + sizeof(EFI_DEVICE_PATH),
                                (void **)&result), L"allocate file device path");
    copy_bytes(result, base, prefix);
    FILEPATH_DEVICE_PATH *file = (FILEPATH_DEVICE_PATH *)((UINT8 *)result + prefix);
    file->Header.Type = MEDIA_DEVICE_PATH;
    file->Header.SubType = MEDIA_FILEPATH_DP;
    SetDevicePathNodeLength(&file->Header, file_size);
    copy_bytes(file->PathName, path, (chars + 1) * sizeof(CHAR16));
    EFI_DEVICE_PATH *end = (EFI_DEVICE_PATH *)((UINT8 *)file + file_size);
    SetDevicePathEndNode(end);
    return result;
}

static EFI_HANDLE load(EFI_HANDLE volume, CHAR16 *path, BOOLEAN driver) {
    EFI_DEVICE_PATH *dp = file_path(volume, path);
    EFI_HANDLE image = NULL;
    EFI_STATUS status = bs->LoadImage(FALSE, parent, dp, NULL, 0, &image);
    /* Keep the device path alive: driver LoadedImage/FilePath and hooks may use it. */
    require_ok(status, L"LoadImage (signature, path or image failure)");
    if (!image) stop(L"LoadImage returned no handle", EFI_LOAD_ERROR);
    EFI_LOADED_IMAGE *info = NULL;
    require_ok(bs->HandleProtocol(image, &loaded_guid, (void **)&info), L"get child LoadedImage");
    if (!info || info->DeviceHandle != volume || !info->FilePath)
        stop(L"child has no matching filesystem identity", EFI_SECURITY_VIOLATION);
    if (driver ? (info->ImageCodeType != EfiBootServicesCode && info->ImageCodeType != EfiRuntimeServicesCode)
               : info->ImageCodeType != EfiLoaderCode)
        stop(L"unexpected image subsystem", EFI_UNSUPPORTED);
    /* No caller-controlled command line reaches the UKI or either driver. */
    info->LoadOptions = NULL;
    info->LoadOptionsSize = 0;
    return image;
}

static void start_driver(EFI_HANDLE image, CHAR16 *name) {
    require_ok(bs->StartImage(image, NULL, NULL), name);
    /* Successful drivers remain loaded; never UnloadImage them. */
}

static UINTN append_ascii(char *dst, UINTN pos, const char *s) {
    while (*s) dst[pos++] = *s++;
    return pos;
}

static UINTN append_i32_ascii(char *dst, UINTN pos, INT32 v) {
    UINT32 u;
    if (v < 0) {
        dst[pos++] = '-';
        u = 0U - (UINT32)v;
    } else {
        u = (UINT32)v;
    }
    char rev[10];
    UINTN n = 0;
    do {
        rev[n++] = (char)('0' + (u % 10U));
        u /= 10U;
    } while (u > 0U);
    while (n > 0U) dst[pos++] = rev[--n];
    return pos;
}

static UINTN format_bgrt_json(char *buf, INT32 xoff, INT32 yoff, UINT8 status) {
    UINTN p = 0;
    p = append_ascii(buf, p, "{\"xoffset\":");
    p = append_i32_ascii(buf, p, xoff);
    p = append_ascii(buf, p, ",\"yoffset\":");
    p = append_i32_ascii(buf, p, yoff);
    p = append_ascii(buf, p, ",\"status\":");
    p = append_i32_ascii(buf, p, (INT32)status);
    p = append_ascii(buf, p, "}\n");
    return p;
}

static BOOLEAN find_acpi_bgrt(const UINT8 **bmp_out, UINT32 *bmp_size_out,
                              INT32 *xoff_out, INT32 *yoff_out, UINT8 *status_out) {
    if (!st || !st->ConfigurationTable || !st->NumberOfTableEntries) return FALSE;
    UINTN limit = st->NumberOfTableEntries < 1024 ? st->NumberOfTableEntries : 1024;
    const UINT8 *rsdp = NULL;
    for (UINTN i = 0; i < limit; i++) {
        if (same_bytes(&st->ConfigurationTable[i].VendorGuid, &acpi20_guid, sizeof acpi20_guid)) {
            rsdp = (const UINT8 *)st->ConfigurationTable[i].VendorTable;
            break;
        }
    }
    if (!rsdp || !same_bytes(rsdp, "RSD PTR ", 8) || rsdp[15] < 2) return FALSE;
    UINT64 xsdt_addr = 0;
    copy_bytes(&xsdt_addr, rsdp + 24, 8);
    if (!xsdt_addr) return FALSE;

    const UINT8 *xsdt = (const UINT8 *)(UINTN)xsdt_addr;
    if (!same_bytes(xsdt, "XSDT", 4)) return FALSE;
    UINT32 xsdt_len = 0;
    copy_bytes(&xsdt_len, xsdt + 4, 4);
    if (xsdt_len < 36 || xsdt_len > 65536) return FALSE;

    UINTN entries = (xsdt_len - 36) / 8;
    const UINT8 *bgrt = NULL;
    for (UINTN i = 0; i < entries; i++) {
        UINT64 tbl_addr = 0;
        copy_bytes(&tbl_addr, xsdt + 36 + i * 8, 8);
        if (!tbl_addr) continue;
        const UINT8 *tbl = (const UINT8 *)(UINTN)tbl_addr;
        if (!same_bytes(tbl, "BGRT", 4)) continue;
        UINT32 tbl_len = 0;
        copy_bytes(&tbl_len, tbl + 4, 4);
        if (tbl_len >= 56) {
            bgrt = tbl;
            break;
        }
    }
    if (!bgrt) return FALSE;

    UINT16 version = 0;
    copy_bytes(&version, bgrt + 36, 2);
    UINT8 status = bgrt[38];
    UINT8 image_type = bgrt[39];
    UINT64 image_addr = 0;
    copy_bytes(&image_addr, bgrt + 40, 8);
    INT32 xoff = 0, yoff = 0;
    copy_bytes(&xoff, bgrt + 48, 4);
    copy_bytes(&yoff, bgrt + 52, 4);
    if (version != 1 || image_type != 0 || !image_addr) return FALSE;

    const UINT8 *bmp = (const UINT8 *)(UINTN)image_addr;
    if (bmp[0] != 'B' || bmp[1] != 'M') return FALSE;
    UINT32 bf_size = 0;
    copy_bytes(&bf_size, bmp + 2, 4);
    if (bf_size < 54 || bf_size > 16U * 1024U * 1024U) return FALSE;

    *bmp_out = bmp;
    *bmp_size_out = bf_size;
    *xoff_out = xoff;
    *yoff_out = yoff;
    *status_out = status;
    return TRUE;
}

static BOOLEAN bgrt_cache_up_to_date(EFI_FILE_HANDLE root, const UINT8 *bmp, UINT32 bf_size,
                                     const char *json_buf, UINTN json_len) {
    EFI_FILE_HANDLE f_bmp = NULL, f_json = NULL;
    if (!root || !root->Open) return FALSE;
    if (root->Open(root, &f_bmp, L"\\EFI\\el2\\bgrt.bmp", EFI_FILE_MODE_READ, 0) != EFI_SUCCESS || !f_bmp)
        return FALSE;

    BOOLEAN bmp_ok = FALSE;
    if (f_bmp->GetInfo) {
        _Alignas(8) UINT8 info_buf[__builtin_offsetof(EFI_FILE_INFO, FileName) + 64];
        UINTN info_sz = sizeof info_buf;
        if (f_bmp->GetInfo(f_bmp, &file_info_guid, &info_sz, info_buf) == EFI_SUCCESS &&
            info_sz >= __builtin_offsetof(EFI_FILE_INFO, FileName)) {
            const EFI_FILE_INFO *fi = (const EFI_FILE_INFO *)info_buf;
            bmp_ok = (fi->FileSize == (UINT64)bf_size);
        }
    }
    if (bmp_ok && f_bmp->Read) {
        UINT8 hdr[6];
        UINTN hdr_sz = sizeof hdr;
        if (f_bmp->Read(f_bmp, &hdr_sz, hdr) != EFI_SUCCESS ||
            hdr_sz != sizeof hdr || !same_bytes(hdr, bmp, sizeof hdr))
            bmp_ok = FALSE;
    }
    if (f_bmp->Close) f_bmp->Close(f_bmp);
    if (!bmp_ok) return FALSE;

    if (root->Open(root, &f_json, L"\\EFI\\el2\\bgrt.json", EFI_FILE_MODE_READ, 0) != EFI_SUCCESS || !f_json)
        return FALSE;

    BOOLEAN json_ok = FALSE;
    if (f_json->Read) {
        char existing[96];
        UINTN read_sz = sizeof existing;
        if (f_json->Read(f_json, &read_sz, existing) == EFI_SUCCESS &&
            read_sz == json_len && same_bytes(existing, json_buf, json_len))
            json_ok = TRUE;
    }
    if (f_json->Close) f_json->Close(f_json);
    return json_ok;
}

static BOOLEAN write_esp_file(EFI_FILE_HANDLE root, CHAR16 *path, const void *buf, UINTN len) {
    EFI_FILE_HANDLE f = NULL;
    if (root->Open(root, &f, path, EFI_FILE_MODE_READ | EFI_FILE_MODE_WRITE, 0) == EFI_SUCCESS && f) {
        if (f->Delete) f->Delete(f);
        else if (f->Close) f->Close(f);
        f = NULL;
    }
    if (root->Open(root, &f, path,
                   EFI_FILE_MODE_READ | EFI_FILE_MODE_WRITE | EFI_FILE_MODE_CREATE, 0) != EFI_SUCCESS || !f)
        return FALSE;
    UINTN written = len;
    EFI_STATUS st_wr = f->Write ? f->Write(f, &written, (void *)buf) : EFI_UNSUPPORTED;
    if (st_wr == EFI_SUCCESS && f->Flush) f->Flush(f);
    if (f->Close) f->Close(f);
    return st_wr == EFI_SUCCESS && written == len;
}

/* Best-effort, strictly non-fatal ACPI BGRT extraction onto the ESP so DT-booted
 * Linux (which suppresses ACPI table enumeration under EL2 DTB boot) can dissolve
 * the exact in-memory ASUS UEFI boot splash with zero Flash wear on repeat boots. */
static void cache_acpi_bgrt(EFI_HANDLE esp_handle) {
    const UINT8 *bmp = NULL;
    UINT32 bf_size = 0;
    INT32 xoff = 0, yoff = 0;
    UINT8 status = 0;
    if (!esp_handle || !bs || !bs->HandleProtocol) return;
    if (!find_acpi_bgrt(&bmp, &bf_size, &xoff, &yoff, &status)) return;

    EFI_SIMPLE_FILE_SYSTEM_PROTOCOL *vol = NULL;
    if (bs->HandleProtocol(esp_handle, &fs_guid, (void **)&vol) != EFI_SUCCESS ||
        !vol || !vol->OpenVolume)
        return;

    EFI_FILE_HANDLE root = NULL;
    if (vol->OpenVolume(vol, &root) != EFI_SUCCESS || !root || !root->Open) return;

    char json_buf[96];
    UINTN json_len = format_bgrt_json(json_buf, xoff, yoff, status);

    if (!bgrt_cache_up_to_date(root, bmp, bf_size, json_buf, json_len)) {
        EFI_FILE_HANDLE dir = NULL;
        if (root->Open(root, &dir, L"\\EFI",
                       EFI_FILE_MODE_READ | EFI_FILE_MODE_WRITE | EFI_FILE_MODE_CREATE,
                       EFI_FILE_DIRECTORY) == EFI_SUCCESS && dir && dir->Close)
            dir->Close(dir);
        dir = NULL;
        if (root->Open(root, &dir, L"\\EFI\\el2",
                       EFI_FILE_MODE_READ | EFI_FILE_MODE_WRITE | EFI_FILE_MODE_CREATE,
                       EFI_FILE_DIRECTORY) == EFI_SUCCESS && dir && dir->Close)
            dir->Close(dir);

        if (write_esp_file(root, L"\\EFI\\el2\\bgrt.bmp", bmp, (UINTN)bf_size))
            (void)write_esp_file(root, L"\\EFI\\el2\\bgrt.json", json_buf, json_len);
    }

    if (root->Close) root->Close(root);
}

EFI_STATUS EFIAPI efi_main(EFI_HANDLE image, EFI_SYSTEM_TABLE *table) {
    parent = image; st = table; bs = st->BootServices;
    (void)banner;
    conout_muted = FALSE;
    mute_conout();
    require_ok(bs->SetWatchdogTimer(0, 0, 0, NULL), L"disable boot watchdog");
    require_secure_boot();
    EFI_LOADED_IMAGE *self = NULL;
    require_ok(bs->HandleProtocol(parent, &loaded_guid, (void **)&self), L"get launcher LoadedImage");
    if (!self || !self->DeviceHandle) stop(L"launcher has no ESP device handle", EFI_NOT_FOUND);
    void *fs = NULL;
    require_ok(bs->HandleProtocol(self->DeviceHandle, &fs_guid, &fs), L"launcher is not on a filesystem");
    EFI_HANDLE boot = find_boot();
    if (boot == self->DeviceHandle) stop(L"XBOOTLDR must differ from ESP", EFI_SECURITY_VIOLATION);
    /* Preserve the usual driver-before-OS allocation and hook order. */
    EFI_HANDLE qebspil = load(self->DeviceHandle, QEBSPIL_PATH, TRUE);
    start_driver(qebspil, L"qebspil");
    EFI_HANDLE slbounce = load(self->DeviceHandle, SLBOUNCE_PATH, TRUE);
    start_driver(slbounce, L"slbounce");
    EFI_HANDLE uki = load(boot, UKI_PATH, FALSE);
    cache_acpi_bgrt(self->DeviceHandle);
    /* Keep ConOut muted across StartImage(uki) so qebspil's DTB and
     * ExitBootServices callbacks do not paint text over the firmware BGRT. */
    EFI_STATUS status = bs->StartImage(uki, NULL, NULL);
    /* Even EFI_SUCCESS means the OS returned; it is never a menu fallback. */
    stop(L"UKI returned", status);
}
