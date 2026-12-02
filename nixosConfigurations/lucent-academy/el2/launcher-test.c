/* Host-side firmware mocks: no payload is executed. */
#include <assert.h>
#include <setjmp.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <efi.h>
static jmp_buf stopped;
static EFI_STATUS stopped_status;
static void __attribute__((noreturn)) launcher_test_stop(CHAR16 *where, EFI_STATUS status) {
    (void)where; stopped_status = status;
    if (getenv("LAUNCHER_TEST_VERBOSE")) {
        for (UINTN i = 0; where[i]; i++) fputc((char)where[i], stderr);
        fprintf(stderr, " status=%llx\n", (unsigned long long)status);
    }
    longjmp(stopped, 1);
}
#define LAUNCHER_TEST
#include "launcher.c"

#define HANDLE(n) ((EFI_HANDLE)(unsigned long)(n))
static struct { UINT8 hd[HD_NODE_SIZE]; EFI_DEVICE_PATH end; } disk;
static EFI_DEVICE_PATH esp_dp;
static EFI_LOADED_IMAGE infos[5];
static int loads, starts, fail_load, fail_start, duplicate, missing, insecure, wrong_volume;
static char conout_buf[2048];
static size_t conout_len;
static int conout_clears, conout_cursor_calls;
static BOOLEAN conout_cursor_visible;
static SIMPLE_TEXT_OUTPUT_INTERFACE conout;

/* Mock ESP filesystem backing store for `\EFI\el2\bgrt.bmp` and `\EFI\el2\bgrt.json`. */
typedef struct {
    BOOLEAN exists;
    UINT8 data[512];
    UINTN size;
} mock_esp_blob_t;

static mock_esp_blob_t esp_bmp, esp_json;
static int esp_writes, esp_deletes, esp_reads, fail_esp_write;

typedef struct {
    EFI_FILE_PROTOCOL proto;
    int kind; /* 0 = root/dir, 1 = bmp, 2 = json */
    UINTN pos;
} mock_file_t;

static BOOLEAN eq_wstr(const CHAR16 *a, const CHAR16 *b) {
    while (*a && *b) {
        if (*a != *b) return FALSE;
        a++; b++;
    }
    return *a == *b;
}

static mock_esp_blob_t *blob_for_kind(int kind) {
    return kind == 1 ? &esp_bmp : kind == 2 ? &esp_json : NULL;
}

static EFI_STATUS EFIAPI mock_file_close(EFI_FILE_HANDLE h) {
    free(h);
    return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI mock_file_delete(EFI_FILE_HANDLE h) {
    mock_file_t *mf = (mock_file_t *)h;
    mock_esp_blob_t *b = blob_for_kind(mf->kind);
    if (b) {
        b->exists = FALSE;
        b->size = 0;
        esp_deletes++;
    }
    free(mf);
    return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI mock_file_read(EFI_FILE_HANDLE h, UINTN *sz, VOID *buf) {
    mock_file_t *mf = (mock_file_t *)h;
    mock_esp_blob_t *b = blob_for_kind(mf->kind);
    if (!b || !b->exists) return EFI_NOT_FOUND;
    UINTN avail = mf->pos < b->size ? b->size - mf->pos : 0;
    UINTN n = *sz < avail ? *sz : avail;
    if (n) memcpy(buf, b->data + mf->pos, n);
    mf->pos += n;
    *sz = n;
    esp_reads++;
    return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI mock_file_write(EFI_FILE_HANDLE h, UINTN *sz, VOID *buf) {
    if (fail_esp_write) return EFI_WRITE_PROTECTED;
    mock_file_t *mf = (mock_file_t *)h;
    mock_esp_blob_t *b = blob_for_kind(mf->kind);
    if (!b) return EFI_UNSUPPORTED;
    assert(mf->pos + *sz <= sizeof b->data);
    memcpy(b->data + mf->pos, buf, *sz);
    mf->pos += *sz;
    if (mf->pos > b->size) b->size = mf->pos;
    b->exists = TRUE;
    esp_writes++;
    return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI mock_file_flush(EFI_FILE_HANDLE h) {
    (void)h;
    return fail_esp_write ? EFI_WRITE_PROTECTED : EFI_SUCCESS;
}

static EFI_STATUS EFIAPI mock_file_get_info(EFI_FILE_HANDLE h, EFI_GUID *type, UINTN *sz, VOID *buf) {
    mock_file_t *mf = (mock_file_t *)h;
    assert(same_bytes(type, &file_info_guid, sizeof file_info_guid));
    mock_esp_blob_t *b = blob_for_kind(mf->kind);
    if (!b || !b->exists) return EFI_NOT_FOUND;
    if (*sz < SIZE_OF_EFI_FILE_INFO + 2) {
        *sz = SIZE_OF_EFI_FILE_INFO + 2;
        return EFI_BUFFER_TOO_SMALL;
    }
    memset(buf, 0, SIZE_OF_EFI_FILE_INFO + 2);
    EFI_FILE_INFO *fi = (EFI_FILE_INFO *)buf;
    fi->Size = SIZE_OF_EFI_FILE_INFO + 2;
    fi->FileSize = b->size;
    fi->PhysicalSize = b->size;
    *sz = SIZE_OF_EFI_FILE_INFO + 2;
    return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI mock_file_open(EFI_FILE_HANDLE h, EFI_FILE_HANDLE *out, CHAR16 *name,
                                        UINT64 mode, UINT64 attrs) {
    (void)h;
    int kind = -1;
    if (eq_wstr(name, L"\\EFI") || eq_wstr(name, L"\\EFI\\el2")) {
        assert((attrs & EFI_FILE_DIRECTORY) != 0);
        if (fail_esp_write && (mode & EFI_FILE_MODE_WRITE)) return EFI_WRITE_PROTECTED;
        kind = 0;
    } else if (eq_wstr(name, L"\\EFI\\el2\\bgrt.bmp")) {
        kind = 1;
    } else if (eq_wstr(name, L"\\EFI\\el2\\bgrt.json")) {
        kind = 2;
    } else {
        return EFI_NOT_FOUND;
    }

    mock_esp_blob_t *b = blob_for_kind(kind);
    if (b) {
        if ((mode & EFI_FILE_MODE_WRITE) && fail_esp_write) return EFI_WRITE_PROTECTED;
        if (!b->exists) {
            if (!(mode & EFI_FILE_MODE_CREATE)) return EFI_NOT_FOUND;
            b->exists = TRUE;
            b->size = 0;
        }
    }

    mock_file_t *nf = calloc(1, sizeof *nf);
    assert(nf);
    nf->proto.Revision = EFI_FILE_PROTOCOL_REVISION;
    nf->proto.Open = mock_file_open;
    nf->proto.Close = mock_file_close;
    nf->proto.Delete = mock_file_delete;
    nf->proto.Read = mock_file_read;
    nf->proto.Write = mock_file_write;
    nf->proto.GetInfo = mock_file_get_info;
    nf->proto.Flush = mock_file_flush;
    nf->kind = kind;
    nf->pos = 0;
    *out = &nf->proto;
    return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI mock_open_volume(EFI_SIMPLE_FILE_SYSTEM_PROTOCOL *this_fs, EFI_FILE_HANDLE *root) {
    (void)this_fs;
    mock_file_t *rf = calloc(1, sizeof *rf);
    assert(rf);
    rf->proto.Revision = EFI_FILE_PROTOCOL_REVISION;
    rf->proto.Open = mock_file_open;
    rf->proto.Close = mock_file_close;
    rf->kind = 0;
    *root = &rf->proto;
    return EFI_SUCCESS;
}

static EFI_SIMPLE_FILE_SYSTEM_PROTOCOL mock_esp_fs = {
    .Revision = EFI_SIMPLE_FILE_SYSTEM_PROTOCOL_REVISION,
    .OpenVolume = mock_open_volume,
};

static EFI_STATUS EFIAPI mock_output_string(SIMPLE_TEXT_OUTPUT_INTERFACE *out, CHAR16 *text) {
    assert(out == &conout && text);
    for (UINTN i = 0; text[i]; i++) {
        assert(conout_len + 1 < sizeof conout_buf);
        conout_buf[conout_len++] = (char)text[i];
    }
    conout_buf[conout_len] = '\0';
    return EFI_SUCCESS;
}
static EFI_STATUS EFIAPI mock_clear_screen(SIMPLE_TEXT_OUTPUT_INTERFACE *out) {
    assert(out == &conout);
    conout_clears++;
    return EFI_SUCCESS;
}
static EFI_STATUS EFIAPI mock_enable_cursor(SIMPLE_TEXT_OUTPUT_INTERFACE *out, BOOLEAN enable) {
    assert(out == &conout);
    conout_cursor_calls++;
    conout_cursor_visible = enable;
    return EFI_SUCCESS;
}
static EFI_STATUS EFIAPI mock_variable(CHAR16 *name, EFI_GUID *guid, UINT32 *attrs, UINTN *n, void *data) {
    (void)guid; (void)attrs; assert(*n == 1);
    *(UINT8 *)data = name[2] == 'c' ? !insecure : 0;
    return EFI_SUCCESS;
}
static EFI_STATUS EFIAPI mock_watchdog(UINTN timeout, UINT64 code, UINTN n, CHAR16 *data) {
    (void)code; (void)n; (void)data; assert(timeout == 0); return EFI_SUCCESS;
}
static EFI_STATUS EFIAPI mock_protocol(EFI_HANDLE handle, EFI_GUID *guid, void **out) {
    if (same_bytes(guid, &loaded_guid, sizeof *guid)) {
        unsigned long i = (unsigned long)handle;
        assert(i >= 1 && i <= 4); *out = &infos[i];
    } else if (same_bytes(guid, &dp_guid, sizeof *guid)) {
        *out = handle == HANDLE(10) ? (void *)&esp_dp : (void *)&disk;
    } else {
        assert(same_bytes(guid, &fs_guid, sizeof *guid));
        *out = handle == HANDLE(10) ? (void *)&mock_esp_fs : HANDLE(99);
    }
    return EFI_SUCCESS;
}
static EFI_STATUS EFIAPI mock_locate(EFI_LOCATE_SEARCH_TYPE type, EFI_GUID *guid, void *key, UINTN *n, EFI_HANDLE **out) {
    (void)type; (void)guid; (void)key;
    *n = duplicate ? 3 : 2; *out = malloc(*n * sizeof **out);
    (*out)[0] = HANDLE(10); (*out)[1] = HANDLE(20);
    if (duplicate) (*out)[2] = HANDLE(21);
    if (missing) memset(disk.hd + 24, 0, 16);
    return EFI_SUCCESS;
}
static EFI_STATUS EFIAPI mock_alloc(EFI_MEMORY_TYPE type, UINTN n, void **out) {
    (void)type; *out = malloc(n); assert(*out); return EFI_SUCCESS;
}
static EFI_STATUS EFIAPI mock_free(void *p) { free(p); return EFI_SUCCESS; }
static EFI_STATUS EFIAPI mock_load(BOOLEAN policy, EFI_HANDLE p, EFI_DEVICE_PATH *path, void *buf, UINTN n, EFI_HANDLE *out) {
    assert(!policy && p == HANDLE(1) && !buf && !n);
    ++loads; if (loads == fail_load) return EFI_SECURITY_VIOLATION;
    assert(starts == loads - 1); /* Drivers initialize before the next load. */
    EFI_DEVICE_PATH *node = path;
    while (DevicePathType(node) != MEDIA_DEVICE_PATH || node->SubType != MEDIA_FILEPATH_DP)
        node = NextDevicePathNode(node);
    CHAR16 *expected = loads == 1 ? QEBSPIL_PATH : loads == 2 ? SLBOUNCE_PATH : UKI_PATH;
    UINTN chars = 0; while (expected[chars]) chars++;
    assert(same_bytes(((FILEPATH_DEVICE_PATH *)node)->PathName, expected, (chars + 1) * 2));
    *out = HANDLE(loads + 1);
    EFI_LOADED_IMAGE *info = &infos[loads + 1];
    info->DeviceHandle = wrong_volume ? HANDLE(99) : loads == 3 ? HANDLE(20) : HANDLE(10);
    info->FilePath = node;
    info->ImageCodeType = loads == 3 ? EfiLoaderCode : EfiBootServicesCode;
    info->LoadOptions = HANDLE(99); info->LoadOptionsSize = 123;
    return EFI_SUCCESS;
}
static EFI_STATUS EFIAPI mock_start(EFI_HANDLE handle, UINTN *n, CHAR16 **data) {
    assert(!n && !data); ++starts; assert(loads == starts);
    assert(handle == HANDLE(starts + 1));
    assert(!infos[starts + 1].LoadOptions && !infos[starts + 1].LoadOptionsSize);
    if (st->ConOut) {
        if (starts == 1) {
            if (st->ConOut->ClearScreen) assert(st->ConOut->ClearScreen(st->ConOut) == EFI_SUCCESS);
            if (st->ConOut->EnableCursor) assert(st->ConOut->EnableCursor(st->ConOut, TRUE) == EFI_SUCCESS);
            assert(st->ConOut->OutputString(st->ConOut, L"Hello World!\r\n") == EFI_SUCCESS);
        } else if (starts == 2) {
            assert(st->ConOut->OutputString(st->ConOut, L"===[ slbounce ]===\r\n") == EFI_SUCCESS);
        } else if (starts == 3) {
            /* Simulate qebspil DTB + ExitBootServices callbacks inside UKI StartImage. */
            assert(st->ConOut->OutputString(st->ConOut, L"qebspil: QMP: load_state adsp on\r\n") == EFI_SUCCESS);
        }
        assert(conout_len == 0 && conout_clears == 0 && conout_cursor_calls == 0);
    }
    return starts == fail_start ? EFI_DEVICE_ERROR : EFI_SUCCESS;
}
static SIMPLE_TEXT_OUTPUT_INTERFACE conout = {
    .OutputString = mock_output_string,
    .ClearScreen = mock_clear_screen,
    .EnableCursor = mock_enable_cursor,
};
static EFI_BOOT_SERVICES services = {
    .SetWatchdogTimer = mock_watchdog, .HandleProtocol = mock_protocol,
    .LocateHandleBuffer = mock_locate, .AllocatePool = mock_alloc,
    .FreePool = mock_free, .LoadImage = mock_load, .StartImage = mock_start,
};
static EFI_RUNTIME_SERVICES runtime = { .GetVariable = mock_variable };
static EFI_SYSTEM_TABLE table = { .ConOut = &conout, .BootServices = &services, .RuntimeServices = &runtime };
static void run(int expected_loads, int expected_starts, EFI_STATUS status) {
    loads = starts = 0; memset(infos, 0, sizeof infos);
    conout_buf[0] = '\0'; conout_len = 0;
    conout_clears = conout_cursor_calls = 0; conout_cursor_visible = FALSE;
    infos[1].DeviceHandle = HANDLE(10);
    memset(&disk, 0, sizeof disk);
    disk.hd[0] = MEDIA_DEVICE_PATH; disk.hd[1] = MEDIA_HARDDRIVE_DP;
    disk.hd[2] = HD_NODE_SIZE;
    disk.hd[40] = MBR_TYPE_EFI_PARTITION_TABLE_HEADER;
    disk.hd[41] = SIGNATURE_TYPE_GUID;
    copy_bytes(disk.hd + 24, &boot_partuuid, sizeof boot_partuuid);
    SetDevicePathEndNode(&disk.end); SetDevicePathEndNode(&esp_dp);
    EFI_TEXT_OUTPUT_STRING saved_out = conout.OutputString;
    EFI_TEXT_CLEAR_SCREEN saved_clear = conout.ClearScreen;
    EFI_TEXT_ENABLE_CURSOR saved_cursor = conout.EnableCursor;
    if (!setjmp(stopped)) { efi_main(HANDLE(1), &table); assert(0 && "must not return"); }
    assert(loads == expected_loads && starts == expected_starts && stopped_status == status);
    if (table.ConOut) {
        assert(conout.OutputString == saved_out);
        assert(conout.ClearScreen == saved_clear);
        assert(conout.EnableCursor == saved_cursor);
        assert(conout_clears == 0);
        if (saved_cursor) assert(conout_cursor_calls == 1 && conout_cursor_visible == TRUE);
        assert(strstr(conout_buf, "EL2 launcher STOP: ") != NULL);
        assert(strstr(conout_buf, "Entry-scoped") == NULL);
        assert(strstr(conout_buf, "Hello World!") == NULL);
        assert(strstr(conout_buf, "===[ slbounce ]===") == NULL);
        assert(strstr(conout_buf, "qebspil: QMP") == NULL);
    }
}
int main(void) {
    run(3, 3, EFI_SUCCESS); /* UKI return, even success, must stop. */
    for (fail_load = 1; fail_load <= 3; fail_load++) run(fail_load, fail_load - 1, EFI_SECURITY_VIOLATION);
    fail_load = 0;
    for (fail_start = 1; fail_start <= 3; fail_start++) run(fail_start, fail_start, EFI_DEVICE_ERROR);
    fail_start = 0;
    duplicate = 1; run(0, 0, EFI_SECURITY_VIOLATION); duplicate = 0;
    missing = 1; run(0, 0, EFI_NOT_FOUND); missing = 0;
    insecure = 1; run(0, 0, EFI_SECURITY_VIOLATION); insecure = 0;
    wrong_volume = 1; run(1, 0, EFI_SECURITY_VIOLATION); wrong_volume = 0;
    conout.ClearScreen = NULL; conout.EnableCursor = NULL;
    run(3, 3, EFI_SUCCESS);
    conout.ClearScreen = mock_clear_screen; conout.EnableCursor = mock_enable_cursor;
    table.ConOut = NULL;
    run(3, 3, EFI_SUCCESS);
    table.ConOut = &conout;
    EFI_DEVICE_PATH malformed = { .Type = MEDIA_DEVICE_PATH, .SubType = MEDIA_HARDDRIVE_DP };
    UINTN size;
    assert(path_size(&malformed, &size) == EFI_COMPROMISED_DATA);

    /* Verify best-effort ACPI 2.0 BGRT extraction (unaligned XSDT + idempotency + non-fatal errors). */
    UINT8 arena[512];
    memset(arena, 0, sizeof arena);
    UINT8 *rsdp = arena + 1;   /* deliberately odd-aligned */
    UINT8 *xsdt = arena + 43;  /* deliberately odd-aligned */
    UINT8 *dummy = arena + 99; /* non-BGRT table */
    UINT8 *bgrt = arena + 157; /* deliberately odd-aligned */
    UINT8 *bmp = arena + 229;  /* deliberately odd-aligned */

    UINT32 bmp_sz = 126;
    bmp[0] = 'B'; bmp[1] = 'M';
    memcpy(bmp + 2, &bmp_sz, 4);
    UINT32 off_bits = 54, dib_sz = 40;
    INT32 bw = 6, bh = 4;
    UINT16 planes = 1, bpp = 24;
    memcpy(bmp + 10, &off_bits, 4);
    memcpy(bmp + 14, &dib_sz, 4);
    memcpy(bmp + 18, &bw, 4);
    memcpy(bmp + 22, &bh, 4);
    memcpy(bmp + 26, &planes, 2);
    memcpy(bmp + 28, &bpp, 2);
    for (UINT32 k = 54; k < bmp_sz; k++) bmp[k] = (UINT8)(0x30 + (k & 0x3f));

    memcpy(dummy, "FACP", 4);
    UINT32 dummy_len = 44;
    memcpy(dummy + 4, &dummy_len, 4);

    memcpy(bgrt, "BGRT", 4);
    UINT32 bgrt_len = 56;
    UINT16 bgrt_ver = 1;
    UINT8 bgrt_status = 1, bgrt_type = 0;
    UINT64 bmp_phys = (UINT64)(UINTN)bmp;
    INT32 xoff = 1080, yoff = 512;
    memcpy(bgrt + 4, &bgrt_len, 4);
    memcpy(bgrt + 36, &bgrt_ver, 2);
    bgrt[38] = bgrt_status;
    bgrt[39] = bgrt_type;
    memcpy(bgrt + 40, &bmp_phys, 8);
    memcpy(bgrt + 48, &xoff, 4);
    memcpy(bgrt + 52, &yoff, 4);

    memcpy(xsdt, "XSDT", 4);
    UINT32 xsdt_len = 36 + 2 * 8;
    UINT64 ptr0 = (UINT64)(UINTN)dummy;
    UINT64 ptr1 = (UINT64)(UINTN)bgrt;
    memcpy(xsdt + 4, &xsdt_len, 4);
    memcpy(xsdt + 36, &ptr0, 8);
    memcpy(xsdt + 44, &ptr1, 8);

    memcpy(rsdp, "RSD PTR ", 8);
    rsdp[15] = 2;
    UINT64 xsdt_phys = (UINT64)(UINTN)xsdt;
    memcpy(rsdp + 24, &xsdt_phys, 8);

    EFI_CONFIGURATION_TABLE cfg_tables[2] = {
        { .VendorGuid = global_guid, .VendorTable = dummy },
        { .VendorGuid = acpi20_guid, .VendorTable = rsdp },
    };
    table.NumberOfTableEntries = 2;
    table.ConfigurationTable = cfg_tables;

    /* 1) Initial extraction writes both bgrt.bmp and bgrt.json to ESP. */
    memset(&esp_bmp, 0, sizeof esp_bmp);
    memset(&esp_json, 0, sizeof esp_json);
    esp_writes = esp_deletes = esp_reads = 0;
    run(3, 3, EFI_SUCCESS);
    assert(esp_writes == 2);
    assert(esp_bmp.exists && esp_bmp.size == bmp_sz);
    assert(memcmp(esp_bmp.data, bmp, bmp_sz) == 0);
    const char *expected_json = "{\"xoffset\":1080,\"yoffset\":512,\"status\":1}\n";
    assert(esp_json.exists && esp_json.size == strlen(expected_json));
    assert(memcmp(esp_json.data, expected_json, esp_json.size) == 0);

    /* 2) Idempotent repeat boot: 0 writes and 0 deletes when bgrt.bmp & bgrt.json already match! */
    esp_writes = esp_deletes = esp_reads = 0;
    run(3, 3, EFI_SUCCESS);
    assert(esp_writes == 0 && esp_deletes == 0 && esp_reads >= 2);

    /* 3) Firmware update shrinks BMP (126 -> 90 bytes): cleanly deletes & rewrites truncated file. */
    UINT32 smaller_sz = 90;
    memcpy(bmp + 2, &smaller_sz, 4);
    esp_writes = esp_deletes = 0;
    run(3, 3, EFI_SUCCESS);
    assert(esp_writes == 2 && esp_deletes == 2);
    assert(esp_bmp.exists && esp_bmp.size == smaller_sz);

    /* 4) Non-fatal resilience: read-only/failing ESP write or bad BGRT never blocks UKI StartImage. */
    UINT32 even_smaller = 78;
    memcpy(bmp + 2, &even_smaller, 4);
    fail_esp_write = 1;
    run(3, 3, EFI_SUCCESS);
    fail_esp_write = 0;

    bmp[0] = 'X';
    run(3, 3, EFI_SUCCESS);

    table.NumberOfTableEntries = 0;
    table.ConfigurationTable = NULL;

    puts("Firmware mock tests passed (19 paths, BGRT ESP cache + idempotency, silent ConOut handoff)");
    return 0;
}
