#define _POSIX_C_SOURCE 200809L

#include <errno.h>
#include <fcntl.h>
#include <getopt.h>
#include <libdrm/drm_fourcc.h>
#include <math.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>
#include <xf86drm.h>
#include <xf86drmMode.h>

#ifndef M_PI
#define M_PI 3.14159265358979323846
#endif

#define PI_F 3.14159265358979323846f
#define MAX_STARS 3600
#define TARGET_STARS 1500
#define NUM_RINGS 6

typedef struct {
    uint8_t r, g, b;
} rgb_t;

typedef enum {
    ORIENT_AUTO = -1,
    ORIENT_NORMAL = 0,
    ORIENT_UPSIDE_DOWN = 1,
    ORIENT_RIGHT = 2,
    ORIENT_LEFT = 3,
} panel_orient_t;

typedef struct {
    uint32_t width;
    uint32_t height;
    rgb_t *pixels; /* row-major, top-to-bottom, width * height */
} bmp_image_t;

typedef struct {
    float sx, sy;
    float tx, ty;
    float theta0;
    float dist_norm;
    float col_frac;
    float r1, r2, r3;
    uint8_t orig_r, orig_g, orig_b;
    uint8_t ring;
} star_t;

typedef struct {
    const char *bmp_path;
    const char *sysfs_dir;
    const char *card_path;
    const char *dump_ppm_dir;
    int xoffset;
    int yoffset;
    bool has_xoffset;
    bool has_yoffset;
    uint32_t offline_width;
    uint32_t offline_height;
    uint32_t duration_ms;
    uint32_t dump_frames;
    float dot_radius;
    rgb_t bg;
    rgb_t c_left;
    rgb_t c_mid;
    rgb_t c_right;
    panel_orient_t orient;
    bool hold_until_signal;
} config_t;

static volatile sig_atomic_t g_stop = 0;

static void on_signal(int sig) {
    (void)sig;
    g_stop = 1;
}

static void install_signal_handlers(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = on_signal;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGINT, &sa, NULL);
    sigaction(SIGTERM, &sa, NULL);
}

/* --- Math & Color Helpers --- */

static inline float clampf(float x, float lo, float hi) {
    if (x < lo) return lo;
    if (x > hi) return hi;
    return x;
}

static inline float lerpf(float a, float b, float u) {
    return a + (b - a) * u;
}

static inline float smoothstepf(float e0, float e1, float x) {
    if (e1 <= e0) return x >= e1 ? 1.0f : 0.0f;
    float u = clampf((x - e0) / (e1 - e0), 0.0f, 1.0f);
    return u * u * (3.0f - 2.0f * u);
}

static inline float ease_out_cubic(float u) {
    float inv = 1.0f - clampf(u, 0.0f, 1.0f);
    return 1.0f - inv * inv * inv;
}

static inline rgb_t lerp_rgb(rgb_t a, rgb_t b, float u) {
    u = clampf(u, 0.0f, 1.0f);
    rgb_t out;
    out.r = (uint8_t)(lerpf((float)a.r, (float)b.r, u) + 0.5f);
    out.g = (uint8_t)(lerpf((float)a.g, (float)b.g, u) + 0.5f);
    out.b = (uint8_t)(lerpf((float)a.b, (float)b.b, u) + 0.5f);
    return out;
}

static inline rgb_t chord_color(const config_t *cfg, float col_frac) {
    float tm = clampf(col_frac, 0.0f, 1.0f);
    if (tm < 0.48f) {
        return lerp_rgb(cfg->c_left, cfg->c_mid, tm / 0.48f);
    }
    return lerp_rgb(cfg->c_mid, cfg->c_right, (tm - 0.48f) / 0.52f);
}

static inline uint32_t hash_u32(uint32_t x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return x;
}

static inline float hash_unit(uint32_t seed) {
    return (float)(hash_u32(seed) & 0x00ffffffu) * (1.0f / 16777216.0f);
}

static int hex_nibble(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static bool parse_rgb(const char *s, rgb_t *out) {
    if (!s || !*s) return false;
    if (s[0] == '#') s++;
    if (strlen(s) == 6 && strchr(s, ',') == NULL) {
        int h0 = hex_nibble(s[0]), h1 = hex_nibble(s[1]);
        int h2 = hex_nibble(s[2]), h3 = hex_nibble(s[3]);
        int h4 = hex_nibble(s[4]), h5 = hex_nibble(s[5]);
        if (h0 < 0 || h1 < 0 || h2 < 0 || h3 < 0 || h4 < 0 || h5 < 0) return false;
        out->r = (uint8_t)((h0 << 4) | h1);
        out->g = (uint8_t)((h2 << 4) | h3);
        out->b = (uint8_t)((h4 << 4) | h5);
        return true;
    }

    char *end = NULL;
    long r = strtol(s, &end, 10);
    if (!end || *end != ',' || r < 0 || r > 255) return false;
    long g = strtol(end + 1, &end, 10);
    if (!end || *end != ',' || g < 0 || g > 255) return false;
    long b = strtol(end + 1, &end, 10);
    if (!end || *end != '\0' || b < 0 || b > 255) return false;

    out->r = (uint8_t)r;
    out->g = (uint8_t)g;
    out->b = (uint8_t)b;
    return true;
}

/* --- Little-Endian Unaligned Readers & Bitfields --- */

static inline uint16_t rd_le16(const uint8_t *p) {
    return (uint16_t)p[0] | ((uint16_t)p[1] << 8);
}

static inline uint32_t rd_le32(const uint8_t *p) {
    return (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static inline int32_t rd_le32s(const uint8_t *p) {
    uint32_t u = rd_le32(p);
    int32_t s;
    memcpy(&s, &u, sizeof(s));
    return s;
}

static uint8_t extract_masked_u8(uint32_t val, uint32_t mask) {
    if (mask == 0) return 0;
    unsigned int shift = 0;
    uint32_t m = mask;
    while ((m & 1u) == 0u) {
        m >>= 1;
        shift++;
    }
    uint32_t v = (val & mask) >> shift;
    if (m == 0xffu) return (uint8_t)v;
    return (uint8_t)((v * 255u + (m >> 1)) / m);
}

/* --- Sysfs & Uncompressed BMP Reader (1/4/8-bit indexed, 16/24/32-bit) --- */

static uint8_t *slurp_file(const char *path, size_t *out_len) {
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return NULL;

    size_t cap = 65536;
    size_t len = 0;
    uint8_t *buf = malloc(cap);
    if (!buf) {
        close(fd);
        return NULL;
    }

    for (;;) {
        if (len == cap) {
            if (cap > 64u * 1024u * 1024u) {
                free(buf);
                close(fd);
                return NULL;
            }
            cap *= 2;
            uint8_t *nb = realloc(buf, cap);
            if (!nb) {
                free(buf);
                close(fd);
                return NULL;
            }
            buf = nb;
        }
        ssize_t n = read(fd, buf + len, cap - len);
        if (n < 0) {
            if (errno == EINTR) continue;
            free(buf);
            close(fd);
            return NULL;
        }
        if (n == 0) break;
        len += (size_t)n;
    }

    close(fd);
    *out_len = len;
    return buf;
}

static bool read_sysfs_int(const char *dir, const char *name, int *out) {
    char path[512];
    int n = snprintf(path, sizeof(path), "%s/%s", dir, name);
    if (n < 0 || (size_t)n >= sizeof(path)) return false;

    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;

    char buf[64];
    ssize_t r = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (r <= 0) return false;
    buf[r] = '\0';

    char *end = NULL;
    long v = strtol(buf, &end, 10);
    if (end == buf) return false;
    *out = (int)v;
    return true;
}

static bool load_bmp_from_bytes(const uint8_t *data, size_t size, bmp_image_t *out) {
    if (size < 54) return false;
    if (data[0] != 'B' || data[1] != 'M') return false;

    uint32_t bf_off_bits = rd_le32(data + 10);
    uint32_t bi_size = rd_le32(data + 14);
    if (bi_size < 40 || 14u + bi_size > size) return false;

    int32_t bi_width = rd_le32s(data + 18);
    int32_t bi_height = rd_le32s(data + 22);
    uint16_t bi_planes = rd_le16(data + 26);
    uint16_t bi_bpp = rd_le16(data + 28);
    uint32_t bi_comp = rd_le32(data + 30);
    uint32_t bi_clr_used = rd_le32(data + 46);

    if (bi_planes != 1 || bi_width <= 0 || bi_width > 16384 || bi_height == 0) return false;
    if (bi_height == INT32_MIN) return false;

    bool top_down = bi_height < 0;
    uint32_t width = (uint32_t)bi_width;
    uint32_t height = top_down ? (uint32_t)(-bi_height) : (uint32_t)bi_height;
    if (height > 16384) return false;

    /* BI_RGB = 0, BI_BITFIELDS = 3 */
    if (bi_comp != 0 && bi_comp != 3) return false;
    if (bi_comp == 3 && bi_bpp != 16 && bi_bpp != 32) return false;
    if (bi_bpp != 1 && bi_bpp != 4 && bi_bpp != 8 && bi_bpp != 16 && bi_bpp != 24 && bi_bpp != 32) {
        return false;
    }
    if (bf_off_bits >= size) return false;

    rgb_t palette[256];
    memset(palette, 0, sizeof(palette));
    if (bi_bpp <= 8) {
        uint32_t max_entries = 1u << bi_bpp;
        uint32_t entries = (bi_clr_used > 0 && bi_clr_used < max_entries) ? bi_clr_used : max_entries;
        size_t pal_off = 14u + (size_t)bi_size;
        for (uint32_t i = 0; i < entries; i++) {
            if (pal_off + (size_t)i * 4u + 3u >= size) break;
            const uint8_t *pe = data + pal_off + (size_t)i * 4u;
            palette[i].b = pe[0];
            palette[i].g = pe[1];
            palette[i].r = pe[2];
        }
    }

    uint32_t r_mask = 0x00ff0000u, g_mask = 0x0000ff00u, b_mask = 0x000000ffu;
    if (bi_bpp == 16) {
        r_mask = 0x7c00u;
        g_mask = 0x03e0u;
        b_mask = 0x001fu;
    }
    if (bi_comp == 3) {
        size_t mask_off = (bi_size >= 52) ? 54u : (14u + (size_t)bi_size);
        if (mask_off + 12u <= size) {
            r_mask = rd_le32(data + mask_off);
            g_mask = rd_le32(data + mask_off + 4u);
            b_mask = rd_le32(data + mask_off + 8u);
        }
    }

    size_t row_stride = (((size_t)width * (size_t)bi_bpp + 31u) / 32u) * 4u;
    size_t raw_row_bytes = ((size_t)width * (size_t)bi_bpp + 7u) / 8u;

    rgb_t *pixels = calloc((size_t)width * (size_t)height, sizeof(rgb_t));
    if (!pixels) return false;

    for (uint32_t row = 0; row < height; row++) {
        uint32_t dst_y = top_down ? row : (height - 1u - row);
        size_t src_off = (size_t)bf_off_bits + (size_t)row * row_stride;
        if (src_off + raw_row_bytes > size) break;

        const uint8_t *src = data + src_off;
        rgb_t *dst = pixels + (size_t)dst_y * (size_t)width;

        for (uint32_t x = 0; x < width; x++) {
            if (bi_bpp == 24) {
                dst[x].b = src[x * 3u + 0u];
                dst[x].g = src[x * 3u + 1u];
                dst[x].r = src[x * 3u + 2u];
            } else if (bi_bpp == 32) {
                uint32_t px = rd_le32(src + x * 4u);
                dst[x].r = extract_masked_u8(px, r_mask);
                dst[x].g = extract_masked_u8(px, g_mask);
                dst[x].b = extract_masked_u8(px, b_mask);
            } else if (bi_bpp == 16) {
                uint32_t px = rd_le16(src + x * 2u);
                dst[x].r = extract_masked_u8(px, r_mask);
                dst[x].g = extract_masked_u8(px, g_mask);
                dst[x].b = extract_masked_u8(px, b_mask);
            } else if (bi_bpp == 8) {
                dst[x] = palette[src[x]];
            } else if (bi_bpp == 4) {
                uint8_t byte = src[x >> 1];
                uint8_t idx = (x & 1u) ? (byte & 0x0fu) : (byte >> 4);
                dst[x] = palette[idx];
            } else if (bi_bpp == 1) {
                uint8_t byte = src[x >> 3];
                uint8_t idx = (byte >> (7u - (x & 7u))) & 1u;
                dst[x] = palette[idx];
            }
        }
    }

    out->width = width;
    out->height = height;
    out->pixels = pixels;
    return true;
}

static bool load_bmp_file(const char *path, bmp_image_t *out) {
    size_t len = 0;
    uint8_t *buf = slurp_file(path, &len);
    if (!buf) return false;
    bool ok = load_bmp_from_bytes(buf, len, out);
    free(buf);
    return ok;
}

static void free_bmp(bmp_image_t *img) {
    free(img->pixels);
    img->pixels = NULL;
    img->width = 0;
    img->height = 0;
}

/* --- 360-Degree Concentric Braille Star-Ring Field --- */

static int cmp_star_angle(const void *a, const void *b) {
    const star_t *sa = (const star_t *)a;
    const star_t *sb = (const star_t *)b;
    if (sa->theta0 < sb->theta0) return -1;
    if (sa->theta0 > sb->theta0) return 1;
    return 0;
}

static size_t build_star_field(
    const bmp_image_t *bmp,
    int xoff,
    int yoff,
    uint32_t lw,
    uint32_t lh,
    star_t *stars,
    size_t max_stars
) {
    if (!bmp || !bmp->pixels || bmp->width == 0 || bmp->height == 0 || max_stars == 0) {
        return 0;
    }

    /* Pass 1: count foreground bright pixels to pick an even spatial stride */
    size_t fg_total = 0;
    for (uint32_t y = 0; y < bmp->height; y++) {
        const rgb_t *row = bmp->pixels + (size_t)y * bmp->width;
        for (uint32_t x = 0; x < bmp->width; x++) {
            uint8_t lum = row[x].r;
            if (row[x].g > lum) lum = row[x].g;
            if (row[x].b > lum) lum = row[x].b;
            if (lum >= 40) fg_total++;
        }
    }
    if (fg_total == 0) return 0;

    uint32_t stride = 1;
    if (fg_total > TARGET_STARS) {
        float ratio = sqrtf((float)fg_total / (float)TARGET_STARS);
        if (ratio > 1.0f) stride = (uint32_t)(ratio + 0.45f);
        if (stride < 1) stride = 1;
    }

    float lcx = (float)xoff + (float)bmp->width * 0.5f;
    float lcy = (float)yoff + (float)bmp->height * 0.5f;
    float logo_rad = hypotf((float)bmp->width * 0.5f, (float)bmp->height * 0.5f);
    if (logo_rad < 1.0f) logo_rad = 1.0f;

    size_t count = 0;
    uint32_t seed_idx = 0;
    for (uint32_t y = stride / 2; y < bmp->height && count < max_stars; y += stride) {
        const rgb_t *row = bmp->pixels + (size_t)y * bmp->width;
        /* Stagger alternate rows by half-stride for organic hexagonal braille spacing */
        uint32_t x_start = ((y / stride) & 1u) ? (stride / 2u) : 0u;
        for (uint32_t x = x_start; x < bmp->width && count < max_stars; x += stride) {
            rgb_t px = row[x];
            uint8_t lum = px.r;
            if (px.g > lum) lum = px.g;
            if (px.b > lum) lum = px.b;
            if (lum < 40) continue;

            float sx = (float)xoff + (float)x;
            float sy = (float)yoff + (float)y;
            float dx = sx - lcx;
            float dy = sy - lcy;

            star_t *st = &stars[count++];
            st->sx = sx;
            st->sy = sy;
            st->r1 = hash_unit(seed_idx * 3u + 1u);
            st->r2 = hash_unit(seed_idx * 3u + 2u);
            st->r3 = hash_unit(seed_idx * 3u + 3u);
            st->theta0 = atan2f(dy + (st->r1 - 0.5f) * 0.5f, dx + (st->r2 - 0.5f) * 0.5f);
            st->dist_norm = clampf(hypotf(dx, dy) / logo_rad, 0.0f, 1.0f);
            st->orig_r = px.r;
            st->orig_g = px.g;
            st->orig_b = px.b;
            seed_idx++;
        }
    }

    if (count == 0) return 0;

    /*
     * Sort stars by initial polar angle so they unwrap smoothly onto 360-degree
     * concentric braille star rings without crossing trajectories.
     */
    qsort(stars, count, sizeof(star_t), cmp_star_angle);

    float scx = (float)lw * 0.5f;
    float scy = (float)lh * 0.5f;
    float iso_r = fminf((float)lw, (float)lh) * 0.5f;
    float max_rx = lerpf(iso_r, (float)lw * 0.495f, 0.75f);
    float max_ry = lerpf(iso_r, (float)lh * 0.485f, 0.75f);

    /*
     * Circumference-weighted ring assignment (1:2:3:4:5:6 across 21 slots)
     * so inner and outer concentric rings have uniform braille arc spacing.
     */
    static const uint8_t ring_lut[21] = {
        5, 3, 4, 2, 5, 1, 4, 3, 5, 2, 4, 0, 5, 3, 4, 2, 5, 1, 4, 3, 5
    };

    for (size_t i = 0; i < count; i++) {
        star_t *st = &stars[i];
        uint8_t ring = ring_lut[i % 21u];
        st->ring = ring;

        float theta_even = -PI_F + (2.0f * PI_F * ((float)i + 0.5f)) / (float)count;
        float theta = theta_even + (st->r1 - 0.5f) * 0.09f;

        /* 6 concentric rings from 16% out to 96% of full screen span */
        float base_ring = 0.16f + 0.16f * (float)ring;
        float radial_u = base_ring + (st->r2 - 0.5f) * 0.06f;

        float tx = scx + cosf(theta) * (max_rx * radial_u);
        float ty = scy + sinf(theta) * (max_ry * radial_u);
        st->tx = clampf(tx, 6.0f, (float)lw - 7.0f);
        st->ty = clampf(ty, 6.0f, (float)lh - 7.0f);
        st->col_frac = clampf(st->tx / (float)(lw > 1 ? lw - 1 : 1), 0.0f, 1.0f);
    }

    return count;
}

/* --- Frame Renderer (Logical Canvas -> Oriented Hardware / PPM Buffer) --- */

static inline uint32_t pack_xrgb(uint8_t r, uint8_t g, uint8_t b) {
    return ((uint32_t)r << 16) | ((uint32_t)g << 8) | (uint32_t)b;
}

static inline void blend_pixel(uint32_t *dst, rgb_t fg, uint32_t alpha_256) {
    if (alpha_256 == 0) return;
    if (alpha_256 >= 256) {
        *dst = pack_xrgb(fg.r, fg.g, fg.b);
        return;
    }
    uint32_t cur = *dst;
    uint32_t br = (cur >> 16) & 0xffu;
    uint32_t bg = (cur >> 8) & 0xffu;
    uint32_t bb = cur & 0xffu;
    uint32_t inv = 256u - alpha_256;
    uint8_t r = (uint8_t)((fg.r * alpha_256 + br * inv) >> 8);
    uint8_t g = (uint8_t)((fg.g * alpha_256 + bg * inv) >> 8);
    uint8_t b = (uint8_t)((fg.b * alpha_256 + bb * inv) >> 8);
    *dst = pack_xrgb(r, g, b);
}

static void draw_star_disc(
    uint32_t *canvas,
    uint32_t lw,
    uint32_t lh,
    float cx,
    float cy,
    float radius,
    rgb_t col,
    float opacity
) {
    if (opacity <= 0.004f) return;

    float outer = radius + 0.65f;
    float inner = fmaxf(0.0f, radius - 0.65f);
    int x0 = (int)floorf(cx - outer);
    int x1 = (int)ceilf(cx + outer);
    int py0 = (int)floorf(cy - outer);
    int py1 = (int)ceilf(cy + outer);

    if (x0 < 0) x0 = 0;
    if (py0 < 0) py0 = 0;
    if (x1 >= (int)lw) x1 = (int)lw - 1;
    if (py1 >= (int)lh) py1 = (int)lh - 1;

    float inv_band = 1.0f / (outer - inner);
    float outer2 = outer * outer;
    float inner2 = inner * inner;

    for (int py = py0; py <= py1; py++) {
        float dy = (float)py - cy;
        float dy2 = dy * dy;
        uint32_t *row = canvas + (size_t)py * lw;
        for (int px = x0; px <= x1; px++) {
            float dx = (float)px - cx;
            float d2 = dx * dx + dy2;
            if (d2 >= outer2) continue;

            float cov;
            if (d2 <= inner2) {
                cov = 1.0f;
            } else {
                float d = sqrtf(d2);
                cov = (outer - d) * inv_band;
            }
            uint32_t a256 = (uint32_t)(opacity * cov * 256.0f + 0.5f);
            blend_pixel(&row[px], col, a256);
        }
    }
}

static void render_logical_frame(
    uint32_t *canvas,
    uint32_t lw,
    uint32_t lh,
    const config_t *cfg,
    const bmp_image_t *bmp,
    int xoff,
    int yoff,
    const star_t *stars,
    size_t num_stars,
    float progress
) {
    float p = clampf(progress, 0.0f, 1.0f);

    /*
     * 1) Background smoothly interpolates from #000000 (exact at p=0)
     *    to target --bg (exact by p >= 0.84).
     */
    rgb_t black = {0, 0, 0};
    float bg_mix = (p <= 0.0f) ? 0.0f : smoothstepf(0.06f, 0.82f, p);
    rgb_t cur_bg = (p >= 1.0f) ? cfg->bg : lerp_rgb(black, cfg->bg, bg_mix);
    uint32_t bg_px = pack_xrgb(cur_bg.r, cur_bg.g, cur_bg.b);

    size_t total_px = (size_t)lw * (size_t)lh;
    for (size_t i = 0; i < total_px; i++) {
        canvas[i] = bg_px;
    }

    if (p >= 1.0f) {
        return;
    }

    /*
     * 2) Frame 0 exact pixel-for-pixel BGRT paste (0-pixel jump from firmware),
     *    melting smoothly into braille stars during p in [0.00, 0.20].
     */
    float bmp_opacity = (p <= 0.0f) ? 1.0f : (1.0f - smoothstepf(0.015f, 0.20f, p));
    if (bmp && bmp->pixels && bmp_opacity > 0.002f) {
        uint32_t bmp_a256 = (p <= 0.0f) ? 256u : (uint32_t)(bmp_opacity * 256.0f + 0.5f);
        for (uint32_t by = 0; by < bmp->height; by++) {
            int dy = yoff + (int)by;
            if (dy < 0 || dy >= (int)lh) continue;
            const rgb_t *src_row = bmp->pixels + (size_t)by * bmp->width;
            uint32_t *dst_row = canvas + (size_t)dy * lw;

            for (uint32_t bx = 0; bx < bmp->width; bx++) {
                int dx = xoff + (int)bx;
                if (dx < 0 || dx >= (int)lw) continue;
                rgb_t sp = src_row[bx];
                if (p <= 0.0f) {
                    dst_row[dx] = pack_xrgb(sp.r, sp.g, sp.b);
                } else {
                    /* Let black BMP background give way to cur_bg while white strokes melt */
                    uint8_t lum = sp.r > sp.g ? (sp.r > sp.b ? sp.r : sp.b) : (sp.g > sp.b ? sp.g : sp.b);
                    if (lum == 0) continue;
                    blend_pixel(&dst_row[dx], sp, bmp_a256);
                }
            }
        }
    }

    if (p <= 0.0f || num_stars == 0) {
        return;
    }

    /*
     * 3) r=2px braille-sized stars expanding concentrically across 360 degrees,
     *    tinting into --c-left / --c-mid / --c-right, then dissolving into --bg.
     */
    float star_in = smoothstepf(0.01f, 0.14f, p);
    for (size_t i = 0; i < num_stars; i++) {
        const star_t *st = &stars[i];

        float start_u = 0.03f + st->dist_norm * 0.08f + (float)st->ring * 0.018f;
        float end_u = 0.80f + st->r1 * 0.14f;
        float u_raw = clampf((p - start_u) / (end_u - start_u), 0.0f, 1.0f);
        float u_exp = ease_out_cubic(u_raw);

        float x = lerpf(st->sx, st->tx, u_exp);
        float y = lerpf(st->sy, st->ty, u_exp);

        float tint_u = smoothstepf(0.06f, 0.46f, u_exp);
        rgb_t orig_c = {st->orig_r, st->orig_g, st->orig_b};
        rgb_t target_c = chord_color(cfg, st->col_frac);
        rgb_t star_col = lerp_rgb(orig_c, target_c, tint_u);

        float vanish_s = 0.60f + st->r3 * 0.15f;
        float vanish_e = vanish_s + 0.24f;
        if (vanish_e > 0.99f) vanish_e = 0.99f;
        float star_out = 1.0f - smoothstepf(vanish_s, vanish_e, p);

        float twinkle = 0.88f + 0.12f * sinf(p * 12.0f + st->r2 * 6.2831853f);
        float alpha = star_in * star_out * twinkle * 0.95f;

        draw_star_disc(canvas, lw, lh, x, y, cfg->dot_radius, star_col, alpha);
    }
}

static void blit_to_drm_fb(
    uint8_t *dst_map,
    uint32_t dst_stride,
    uint32_t pw,
    uint32_t ph,
    const uint32_t *canvas,
    uint32_t lw,
    uint32_t lh,
    panel_orient_t orient
) {
    (void)lh;
    if (orient == ORIENT_NORMAL) {
        for (uint32_t y = 0; y < ph; y++) {
            memcpy(dst_map + (size_t)y * dst_stride, canvas + (size_t)y * lw, (size_t)pw * 4u);
        }
        return;
    }

    if (orient == ORIENT_UPSIDE_DOWN) {
        for (uint32_t py = 0; py < ph; py++) {
            uint32_t *drow = (uint32_t *)(void *)(dst_map + (size_t)py * dst_stride);
            const uint32_t *srow = canvas + (size_t)(ph - 1u - py) * lw;
            for (uint32_t px = 0; px < pw; px++) {
                drow[px] = srow[pw - 1u - px];
            }
        }
        return;
    }

    if (orient == ORIENT_RIGHT) {
        /* Physical Right Side Up (e.g. GPD Pocket 4 1600x2560 -> logical 2560x1600):
         * px = (pw - 1) - ly, py = lx  =>  lx = py, ly = (pw - 1) - px */
        for (uint32_t py = 0; py < ph; py++) {
            uint32_t *drow = (uint32_t *)(void *)(dst_map + (size_t)py * dst_stride);
            uint32_t lx = py;
            for (uint32_t px = 0; px < pw; px++) {
                uint32_t ly = (pw - 1u) - px;
                drow[px] = canvas[(size_t)ly * lw + lx];
            }
        }
        return;
    }

    /* ORIENT_LEFT: px = ly, py = (ph - 1) - lx  =>  lx = (ph - 1) - py, ly = px */
    for (uint32_t py = 0; py < ph; py++) {
        uint32_t *drow = (uint32_t *)(void *)(dst_map + (size_t)py * dst_stride);
        uint32_t lx = (ph - 1u) - py;
        for (uint32_t px = 0; px < pw; px++) {
            uint32_t ly = px;
            drow[px] = canvas[(size_t)ly * lw + lx];
        }
    }
}

/* --- Offline PPM Exporter (--dump-ppm-dir) --- */

static bool write_ppm_frame(
    const char *dir,
    uint32_t frame_idx,
    const uint32_t *canvas,
    uint32_t lw,
    uint32_t lh,
    uint8_t *rgb_scratch
) {
    char path[512];
    int n = snprintf(path, sizeof(path), "%s/frame_%02u.ppm", dir, frame_idx);
    if (n < 0 || (size_t)n >= sizeof(path)) return false;

    FILE *fp = fopen(path, "wb");
    if (!fp) {
        fprintf(stderr, "bgrt-dissolve: cannot open '%s': %s\n", path, strerror(errno));
        return false;
    }

    if (fprintf(fp, "P6\n%u %u\n255\n", lw, lh) < 0) {
        fclose(fp);
        return false;
    }

    size_t total = (size_t)lw * (size_t)lh;
    for (size_t i = 0; i < total; i++) {
        uint32_t px = canvas[i];
        rgb_scratch[i * 3u + 0u] = (uint8_t)((px >> 16) & 0xffu);
        rgb_scratch[i * 3u + 1u] = (uint8_t)((px >> 8) & 0xffu);
        rgb_scratch[i * 3u + 2u] = (uint8_t)(px & 0xffu);
    }

    size_t written = fwrite(rgb_scratch, 3u, total, fp);
    fclose(fp);
    return written == total;
}

static int run_offline_ppm(
    const config_t *cfg,
    const bmp_image_t *bmp,
    int xoff,
    int yoff
) {
    if (mkdir(cfg->dump_ppm_dir, 0755) < 0 && errno != EEXIST) {
        fprintf(stderr, "bgrt-dissolve: mkdir '%s' failed: %s\n", cfg->dump_ppm_dir, strerror(errno));
        return 1;
    }

    uint32_t lw = cfg->offline_width;
    uint32_t lh = cfg->offline_height;
    if (bmp && bmp->pixels) {
        if (!cfg->has_xoffset) xoff = ((int)lw - (int)bmp->width) / 2;
        if (!cfg->has_yoffset) yoff = ((int)lh * 382) / 1000 - (int)bmp->height / 2;
    }

    star_t *stars = calloc(MAX_STARS, sizeof(star_t));
    uint32_t *canvas = malloc((size_t)lw * (size_t)lh * sizeof(uint32_t));
    uint8_t *rgb_scratch = malloc((size_t)lw * (size_t)lh * 3u);
    if (!stars || !canvas || !rgb_scratch) {
        free(stars);
        free(canvas);
        free(rgb_scratch);
        return 1;
    }

    size_t num_stars = build_star_field(bmp, xoff, yoff, lw, lh, stars, MAX_STARS);
    uint32_t frames = cfg->dump_frames < 2 ? 2 : cfg->dump_frames;
    int rc = 0;

    for (uint32_t f = 0; f < frames; f++) {
        if (g_stop) break;
        float progress = (float)f / (float)(frames - 1u);
        render_logical_frame(canvas, lw, lh, cfg, bmp, xoff, yoff, stars, num_stars, progress);
        if (!write_ppm_frame(cfg->dump_ppm_dir, f, canvas, lw, lh, rgb_scratch)) {
            rc = 1;
            break;
        }
    }

    free(rgb_scratch);
    free(canvas);
    free(stars);
    return rc;
}

/* --- DRM KMS Dumb-Buffer Double-Buffered Backend --- */

typedef struct {
    uint32_t handle;
    uint32_t stride;
    uint64_t size;
    uint32_t fb_id;
    uint8_t *map;
} dumb_fb_t;

typedef struct {
    int fd;
    bool is_master;
    uint32_t conn_id;
    uint32_t crtc_id;
    drmModeModeInfo mode;
    panel_orient_t orient;
    dumb_fb_t fb[2];
    int front;
} kms_state_t;

static panel_orient_t query_connector_orientation(int fd, drmModeConnector *conn) {
    panel_orient_t result = ORIENT_AUTO;
    for (int i = 0; i < conn->count_props; i++) {
        drmModePropertyRes *prop = drmModeGetProperty(fd, conn->props[i]);
        if (!prop) continue;
        if (strcmp(prop->name, "panel orientation") == 0 && (prop->flags & DRM_MODE_PROP_ENUM)) {
            uint64_t val = conn->prop_values[i];
            for (int e = 0; e < prop->count_enums; e++) {
                if (prop->enums[e].value == val) {
                    const char *ename = prop->enums[e].name;
                    if (strcmp(ename, "Normal") == 0) result = ORIENT_NORMAL;
                    else if (strcmp(ename, "Upside Down") == 0) result = ORIENT_UPSIDE_DOWN;
                    else if (strcmp(ename, "Right Side Up") == 0) result = ORIENT_RIGHT;
                    else if (strcmp(ename, "Left Side Up") == 0) result = ORIENT_LEFT;
                    break;
                }
            }
            drmModeFreeProperty(prop);
            break;
        }
        drmModeFreeProperty(prop);
    }
    return result;
}

static bool create_dumb_fb(int fd, uint32_t w, uint32_t h, dumb_fb_t *fb) {
    memset(fb, 0, sizeof(*fb));
    if (drmModeCreateDumbBuffer(fd, w, h, 32, 0, &fb->handle, &fb->stride, &fb->size) != 0) {
        return false;
    }

    uint32_t handles[4] = {fb->handle, 0, 0, 0};
    uint32_t pitches[4] = {fb->stride, 0, 0, 0};
    uint32_t offsets[4] = {0, 0, 0, 0};
    if (drmModeAddFB2(fd, w, h, DRM_FORMAT_XRGB8888, handles, pitches, offsets, &fb->fb_id, 0) != 0) {
        if (drmModeAddFB(fd, w, h, 24, 32, fb->stride, fb->handle, &fb->fb_id) != 0) {
            drmModeDestroyDumbBuffer(fd, fb->handle);
            memset(fb, 0, sizeof(*fb));
            return false;
        }
    }

    uint64_t map_off = 0;
    if (drmModeMapDumbBuffer(fd, fb->handle, &map_off) != 0) {
        drmModeRmFB(fd, fb->fb_id);
        drmModeDestroyDumbBuffer(fd, fb->handle);
        memset(fb, 0, sizeof(*fb));
        return false;
    }

    void *ptr = mmap(NULL, (size_t)fb->size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)map_off);
    if (ptr == MAP_FAILED) {
        drmModeRmFB(fd, fb->fb_id);
        drmModeDestroyDumbBuffer(fd, fb->handle);
        memset(fb, 0, sizeof(*fb));
        return false;
    }

    fb->map = (uint8_t *)ptr;
    memset(fb->map, 0, (size_t)fb->size);
    return true;
}

static void destroy_dumb_fb(int fd, dumb_fb_t *fb) {
    if (!fb->size) return;
    if (fb->map && fb->map != MAP_FAILED) {
        munmap(fb->map, (size_t)fb->size);
    }
    if (fb->fb_id) {
        drmModeRmFB(fd, fb->fb_id);
    }
    if (fb->handle) {
        drmModeDestroyDumbBuffer(fd, fb->handle);
    }
    memset(fb, 0, sizeof(*fb));
}

static bool select_connector_and_crtc(int fd, kms_state_t *dctx) {
    uint64_t has_dumb = 0;
    if (drmGetCap(fd, DRM_CAP_DUMB_BUFFER, &has_dumb) < 0 || !has_dumb) {
        return false;
    }

    drmModeRes *res = drmModeGetResources(fd);
    if (!res) return false;

    bool found = false;
    /* Pass 0 prefers an already-active eDP/LVDS/DSI or lit connector; Pass 1 accepts any connected */
    for (int pass = 0; pass < 2 && !found; pass++) {
        for (int i = 0; i < res->count_connectors && !found; i++) {
            drmModeConnector *conn = drmModeGetConnector(fd, res->connectors[i]);
            if (!conn) continue;
            if (conn->connection != DRM_MODE_CONNECTED || conn->count_modes == 0) {
                drmModeFreeConnector(conn);
                continue;
            }

            uint32_t chosen_crtc = 0;
            drmModeModeInfo chosen_mode = conn->modes[0];
            bool active_lit = false;

            for (int m = 0; m < conn->count_modes; m++) {
                if (conn->modes[m].type & DRM_MODE_TYPE_PREFERRED) {
                    chosen_mode = conn->modes[m];
                    break;
                }
            }

            if (conn->encoder_id) {
                drmModeEncoder *enc = drmModeGetEncoder(fd, conn->encoder_id);
                if (enc) {
                    if (enc->crtc_id) {
                        chosen_crtc = enc->crtc_id;
                        drmModeCrtc *crtc = drmModeGetCrtc(fd, chosen_crtc);
                        if (crtc) {
                            if (crtc->mode_valid && crtc->mode.hdisplay > 0) {
                                chosen_mode = crtc->mode;
                                active_lit = true;
                            }
                            drmModeFreeCrtc(crtc);
                        }
                    }
                    drmModeFreeEncoder(enc);
                }
            }

            if (pass == 0 && !active_lit) {
                drmModeFreeConnector(conn);
                continue;
            }

            if (!chosen_crtc) {
                for (int e = 0; e < conn->count_encoders && !chosen_crtc; e++) {
                    drmModeEncoder *enc = drmModeGetEncoder(fd, conn->encoders[e]);
                    if (!enc) continue;
                    for (int c = 0; c < res->count_crtcs; c++) {
                        if (enc->possible_crtcs & (1u << c)) {
                            chosen_crtc = res->crtcs[c];
                            break;
                        }
                    }
                    drmModeFreeEncoder(enc);
                }
            }

            if (chosen_crtc) {
                dctx->conn_id = conn->connector_id;
                dctx->crtc_id = chosen_crtc;
                dctx->mode = chosen_mode;
                dctx->orient = query_connector_orientation(fd, conn);
                found = true;
            }

            drmModeFreeConnector(conn);
        }
    }

    drmModeFreeResources(res);
    return found;
}

static bool is_boot_vga_card(int card_num) {
    char path[128];
    snprintf(path, sizeof(path), "/sys/class/drm/card%d/device", card_num);
    int vga = 0;
    return read_sysfs_int(path, "boot_vga", &vga) && vga == 1;
}

static bool open_drm_display(const config_t *cfg, kms_state_t *dctx) {
    memset(dctx, 0, sizeof(*dctx));
    dctx->fd = -1;
    dctx->orient = ORIENT_AUTO;

    if (cfg->card_path) {
        int fd = open(cfg->card_path, O_RDWR | O_CLOEXEC);
        if (fd < 0) {
            fprintf(stderr, "bgrt-dissolve: cannot open '%s': %s\n", cfg->card_path, strerror(errno));
            return false;
        }
        if (!select_connector_and_crtc(fd, dctx)) {
            close(fd);
            fprintf(stderr, "bgrt-dissolve: no connected dumb-buffer display on '%s'\n", cfg->card_path);
            return false;
        }
        dctx->fd = fd;
    } else {
        /* Pass 0 checks boot_vga=1 cards first; Pass 1 checks all cards.
         * Retry briefly (~750ms max) in case early-boot DRM probe is still settling. */
        for (int attempt = 0; attempt < 30 && dctx->fd < 0 && !g_stop; attempt++) {
            for (int pass = 0; pass < 2 && dctx->fd < 0; pass++) {
                for (int c = 0; c < 16; c++) {
                    if (pass == 0 && !is_boot_vga_card(c)) continue;
                    char dev[64];
                    snprintf(dev, sizeof(dev), "/dev/dri/card%d", c);
                    int fd = open(dev, O_RDWR | O_CLOEXEC);
                    if (fd < 0) continue;
                    if (select_connector_and_crtc(fd, dctx)) {
                        dctx->fd = fd;
                        break;
                    }
                    close(fd);
                }
            }
            if (dctx->fd < 0 && attempt + 1 < 30) {
                struct timespec req = { .tv_sec = 0, .tv_nsec = 25000000l };
                nanosleep(&req, NULL);
            }
        }
        if (dctx->fd < 0) {
            fprintf(stderr, "bgrt-dissolve: no usable DRM display found\n");
            return false;
        }
    }

    if (drmSetMaster(dctx->fd) == 0) {
        dctx->is_master = true;
    }

    uint32_t pw = dctx->mode.hdisplay;
    uint32_t ph = dctx->mode.vdisplay;
    if (!create_dumb_fb(dctx->fd, pw, ph, &dctx->fb[0]) ||
        !create_dumb_fb(dctx->fd, pw, ph, &dctx->fb[1])) {
        destroy_dumb_fb(dctx->fd, &dctx->fb[0]);
        destroy_dumb_fb(dctx->fd, &dctx->fb[1]);
        if (dctx->is_master) drmDropMaster(dctx->fd);
        close(dctx->fd);
        dctx->fd = -1;
        fprintf(stderr, "bgrt-dissolve: failed to allocate DRM dumb buffers\n");
        return false;
    }

    return true;
}

static void close_drm_display(kms_state_t *dctx) {
    if (dctx->fd < 0) return;
    destroy_dumb_fb(dctx->fd, &dctx->fb[0]);
    destroy_dumb_fb(dctx->fd, &dctx->fb[1]);
    if (dctx->is_master) {
        drmDropMaster(dctx->fd);
        dctx->is_master = false;
    }
    close(dctx->fd);
    dctx->fd = -1;
}

static void on_page_flip(
    int fd,
    unsigned int sequence,
    unsigned int tv_sec,
    unsigned int tv_usec,
    void *user_data
) {
    (void)fd;
    (void)sequence;
    (void)tv_sec;
    (void)tv_usec;
    bool *pending = (bool *)user_data;
    *pending = false;
}

static bool wait_page_flip(int fd, bool *pending, int timeout_ms) {
    drmEventContext ev;
    memset(&ev, 0, sizeof(ev));
    ev.version = 2;
    ev.page_flip_handler = on_page_flip;

    struct pollfd pfd;
    pfd.fd = fd;
    pfd.events = POLLIN;

    while (*pending) {
        pfd.revents = 0;
        int r = poll(&pfd, 1, timeout_ms);
        if (r < 0) {
            if (errno == EINTR) {
                if (g_stop) return false;
                continue;
            }
            return false;
        }
        if (r == 0) {
            return false;
        }
        if (pfd.revents & POLLIN) {
            if (drmHandleEvent(fd, &ev) != 0) return false;
        }
    }
    return true;
}

static uint64_t now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000ull + (uint64_t)(ts.tv_nsec / 1000000l);
}

static void sleep_ms(uint32_t ms) {
    struct timespec req;
    req.tv_sec = (time_t)(ms / 1000u);
    req.tv_nsec = (long)(ms % 1000u) * 1000000l;
    nanosleep(&req, NULL);
}

static panel_orient_t orient_from_bgrt_status(int status) {
    int rot = (status >> 1) & 3;
    switch (rot) {
        case 1: return ORIENT_LEFT;
        case 2: return ORIENT_UPSIDE_DOWN;
        case 3: return ORIENT_RIGHT;
        default: return ORIENT_NORMAL;
    }
}

static int run_drm_transition(
    const config_t *cfg,
    const bmp_image_t *bmp,
    int xoff,
    int yoff,
    int bgrt_status
) {
    kms_state_t dctx;
    if (!open_drm_display(cfg, &dctx)) {
        return 1;
    }

    panel_orient_t orient = cfg->orient;
    if (orient == ORIENT_AUTO) {
        orient = dctx.orient;
        if (orient == ORIENT_AUTO) {
            orient = orient_from_bgrt_status(bgrt_status);
        }
    }

    uint32_t pw = dctx.mode.hdisplay;
    uint32_t ph = dctx.mode.vdisplay;
    bool rotated = (orient == ORIENT_LEFT || orient == ORIENT_RIGHT);
    uint32_t lw = rotated ? ph : pw;
    uint32_t lh = rotated ? pw : ph;

    if (bmp && bmp->pixels) {
        if (!cfg->has_xoffset) xoff = ((int)lw - (int)bmp->width) / 2;
        if (!cfg->has_yoffset) yoff = ((int)lh * 382) / 1000 - (int)bmp->height / 2;
    }

    star_t *stars = calloc(MAX_STARS, sizeof(star_t));
    uint32_t *canvas = malloc((size_t)lw * (size_t)lh * sizeof(uint32_t));
    if (!stars || !canvas) {
        free(stars);
        free(canvas);
        close_drm_display(&dctx);
        return 1;
    }

    size_t num_stars = build_star_field(bmp, xoff, yoff, lw, lh, stars, MAX_STARS);

    /* Hide any residual hardware cursor before presenting frame 0 */
    (void)drmModeSetCursor(dctx.fd, dctx.crtc_id, 0, 0, 0);

    /* Render exact Frame 0 (pure black + unmodified BGRT at xoffset,yoffset) BEFORE SetCrtc */
    dctx.front = 0;
    render_logical_frame(canvas, lw, lh, cfg, bmp, xoff, yoff, stars, num_stars, 0.0f);
    blit_to_drm_fb(dctx.fb[0].map, dctx.fb[0].stride, pw, ph, canvas, lw, lh, orient);

    if (drmModeSetCrtc(dctx.fd, dctx.crtc_id, dctx.fb[0].fb_id, 0, 0,
                       &dctx.conn_id, 1, &dctx.mode) != 0) {
        fprintf(stderr, "bgrt-dissolve: drmModeSetCrtc failed: %s\n", strerror(errno));
        free(canvas);
        free(stars);
        close_drm_display(&dctx);
        return 1;
    }

    uint64_t t_start = now_ms();
    uint32_t dur = cfg->duration_ms > 0 ? cfg->duration_ms : 1;
    bool can_pageflip = true;
    bool finished_final = false;

    while (!g_stop && !finished_final) {
        uint64_t elapsed = now_ms() - t_start;
        float progress = (elapsed >= dur) ? 1.0f : ((float)elapsed / (float)dur);
        if (progress >= 1.0f) {
            finished_final = true;
        }

        int back = dctx.front ^ 1;
        render_logical_frame(canvas, lw, lh, cfg, bmp, xoff, yoff, stars, num_stars, progress);
        blit_to_drm_fb(dctx.fb[back].map, dctx.fb[back].stride, pw, ph, canvas, lw, lh, orient);

        if (can_pageflip) {
            bool pending = true;
            int r = drmModePageFlip(dctx.fd, dctx.crtc_id, dctx.fb[back].fb_id,
                                    DRM_MODE_PAGE_FLIP_EVENT, &pending);
            if (r == 0) {
                if (wait_page_flip(dctx.fd, &pending, 200)) {
                    dctx.front = back;
                } else if (g_stop) {
                    /* Drain in-flight flip event briefly before tearing down FBs */
                    (void)wait_page_flip(dctx.fd, &pending, 40);
                    break;
                }
                continue;
            }
            if (errno == EBUSY) {
                sleep_ms(4);
                continue;
            }
            can_pageflip = false;
        }

        /* Fallback for simpledrm / virtual drivers without async page-flip */
        if (drmModeSetCrtc(dctx.fd, dctx.crtc_id, dctx.fb[back].fb_id, 0, 0,
                           &dctx.conn_id, 1, &dctx.mode) == 0) {
            (void)drmModeDirtyFB(dctx.fd, dctx.fb[back].fb_id, NULL, 0);
            dctx.front = back;
        }
        sleep_ms(16);
    }

    /*
     * Optional seamless handoff hold: drop DRM master while keeping the pure --bg
     * framebuffer alive on the CRTC until kmscon takes master and sends SIGTERM.
     */
    if (cfg->hold_until_signal && !g_stop) {
        if (dctx.is_master) {
            drmDropMaster(dctx.fd);
            dctx.is_master = false;
        }
        while (!g_stop) {
            pause();
        }
    }

    free(canvas);
    free(stars);
    close_drm_display(&dctx);
    return 0;
}

/* --- CLI Entrypoint --- */

static void print_usage(const char *prog) {
    printf(
        "Usage: %s [options]\n"
        "\n"
        "Options:\n"
        "  --bmp <path>           Override BGRT BMP path (default: /sys/firmware/acpi/bgrt/image)\n"
        "  --x <px>               Override BGRT X offset\n"
        "  --y <px>               Override BGRT Y offset\n"
        "  --sysfs-bgrt <dir>     Sysfs BGRT directory (default: /sys/firmware/acpi/bgrt)\n"
        "  --card <path>          DRM device path (default: auto-detect /dev/dri/card*)\n"
        "  --orientation <mode>   auto | normal | right | left | upside-down (default: auto)\n"
        "  --duration-ms <ms>     Transition duration in ms (default: 1250)\n"
        "  --bg <R,G,B|#RRGGBB>   Target stage background color (default: 23,16,24)\n"
        "  --c-left <color>       Left chord gradient color (default: 205,156,245)\n"
        "  --c-mid <color>        Middle chord gradient color (default: 234,155,224)\n"
        "  --c-right <color>      Right chord gradient color (default: 243,139,181)\n"
        "  --radius <px>          Star dot radius in pixels (default: 2.0)\n"
        "  --hold-until-signal    Drop DRM master at pure --bg and wait for SIGTERM/SIGINT\n"
        "  --dump-ppm-dir <dir>   Offline mode: render frames as PPM to <dir> without DRM\n"
        "  --dump-frames <count>  Number of offline PPM frames (default: 36 -> frame_00..35)\n"
        "  --width <px>           Canvas width for --dump-ppm-dir (default: 1600)\n"
        "  --height <px>          Canvas height for --dump-ppm-dir (default: 1000)\n"
        "  -h, --help             Show this help\n",
        prog
    );
}

static bool parse_orient_arg(const char *s, panel_orient_t *out) {
    if (strcmp(s, "auto") == 0) { *out = ORIENT_AUTO; return true; }
    if (strcmp(s, "normal") == 0) { *out = ORIENT_NORMAL; return true; }
    if (strcmp(s, "right") == 0) { *out = ORIENT_RIGHT; return true; }
    if (strcmp(s, "left") == 0) { *out = ORIENT_LEFT; return true; }
    if (strcmp(s, "upside-down") == 0 || strcmp(s, "upside_down") == 0) {
        *out = ORIENT_UPSIDE_DOWN;
        return true;
    }
    return false;
}

int main(int argc, char **argv) {
    config_t cfg = {
        .bmp_path = NULL,
        .sysfs_dir = "/sys/firmware/acpi/bgrt",
        .card_path = NULL,
        .dump_ppm_dir = NULL,
        .xoffset = 0,
        .yoffset = 0,
        .has_xoffset = false,
        .has_yoffset = false,
        .offline_width = 1600,
        .offline_height = 1000,
        .duration_ms = 1250,
        .dump_frames = 36,
        .dot_radius = 2.0f,
        .bg = {23, 16, 24},
        .c_left = {205, 156, 245},
        .c_mid = {234, 155, 224},
        .c_right = {243, 139, 181},
        .orient = ORIENT_AUTO,
        .hold_until_signal = false,
    };

    enum {
        OPT_BMP = 1000,
        OPT_X,
        OPT_Y,
        OPT_SYSFS,
        OPT_CARD,
        OPT_ORIENT,
        OPT_DURATION,
        OPT_BG,
        OPT_CLEFT,
        OPT_CMID,
        OPT_CRIGHT,
        OPT_RADIUS,
        OPT_HOLD,
        OPT_DUMP_DIR,
        OPT_DUMP_FRAMES,
        OPT_WIDTH,
        OPT_HEIGHT,
    };

    static const struct option long_opts[] = {
        {"bmp", required_argument, NULL, OPT_BMP},
        {"x", required_argument, NULL, OPT_X},
        {"y", required_argument, NULL, OPT_Y},
        {"sysfs-bgrt", required_argument, NULL, OPT_SYSFS},
        {"card", required_argument, NULL, OPT_CARD},
        {"orientation", required_argument, NULL, OPT_ORIENT},
        {"duration-ms", required_argument, NULL, OPT_DURATION},
        {"bg", required_argument, NULL, OPT_BG},
        {"c-left", required_argument, NULL, OPT_CLEFT},
        {"c-mid", required_argument, NULL, OPT_CMID},
        {"c-right", required_argument, NULL, OPT_CRIGHT},
        {"radius", required_argument, NULL, OPT_RADIUS},
        {"hold-until-signal", no_argument, NULL, OPT_HOLD},
        {"dump-ppm-dir", required_argument, NULL, OPT_DUMP_DIR},
        {"dump-frames", required_argument, NULL, OPT_DUMP_FRAMES},
        {"width", required_argument, NULL, OPT_WIDTH},
        {"height", required_argument, NULL, OPT_HEIGHT},
        {"help", no_argument, NULL, 'h'},
        {NULL, 0, NULL, 0}
    };

    int opt;
    while ((opt = getopt_long(argc, argv, "h", long_opts, NULL)) != -1) {
        switch (opt) {
            case OPT_BMP:
                cfg.bmp_path = optarg;
                break;
            case OPT_X:
                cfg.xoffset = atoi(optarg);
                cfg.has_xoffset = true;
                break;
            case OPT_Y:
                cfg.yoffset = atoi(optarg);
                cfg.has_yoffset = true;
                break;
            case OPT_SYSFS:
                cfg.sysfs_dir = optarg;
                break;
            case OPT_CARD:
                cfg.card_path = optarg;
                break;
            case OPT_ORIENT:
                if (!parse_orient_arg(optarg, &cfg.orient)) {
                    fprintf(stderr, "bgrt-dissolve: invalid --orientation '%s'\n", optarg);
                    return 2;
                }
                break;
            case OPT_DURATION: {
                long v = strtol(optarg, NULL, 10);
                if (v < 1 || v > 60000) {
                    fprintf(stderr, "bgrt-dissolve: invalid --duration-ms '%s'\n", optarg);
                    return 2;
                }
                cfg.duration_ms = (uint32_t)v;
                break;
            }
            case OPT_BG:
                if (!parse_rgb(optarg, &cfg.bg)) {
                    fprintf(stderr, "bgrt-dissolve: invalid --bg '%s'\n", optarg);
                    return 2;
                }
                break;
            case OPT_CLEFT:
                if (!parse_rgb(optarg, &cfg.c_left)) {
                    fprintf(stderr, "bgrt-dissolve: invalid --c-left '%s'\n", optarg);
                    return 2;
                }
                break;
            case OPT_CMID:
                if (!parse_rgb(optarg, &cfg.c_mid)) {
                    fprintf(stderr, "bgrt-dissolve: invalid --c-mid '%s'\n", optarg);
                    return 2;
                }
                break;
            case OPT_CRIGHT:
                if (!parse_rgb(optarg, &cfg.c_right)) {
                    fprintf(stderr, "bgrt-dissolve: invalid --c-right '%s'\n", optarg);
                    return 2;
                }
                break;
            case OPT_RADIUS: {
                float r = strtof(optarg, NULL);
                if (r < 0.5f || r > 16.0f) {
                    fprintf(stderr, "bgrt-dissolve: invalid --radius '%s'\n", optarg);
                    return 2;
                }
                cfg.dot_radius = r;
                break;
            }
            case OPT_HOLD:
                cfg.hold_until_signal = true;
                break;
            case OPT_DUMP_DIR:
                cfg.dump_ppm_dir = optarg;
                break;
            case OPT_DUMP_FRAMES: {
                long v = strtol(optarg, NULL, 10);
                if (v < 2 || v > 1000) {
                    fprintf(stderr, "bgrt-dissolve: invalid --dump-frames '%s'\n", optarg);
                    return 2;
                }
                cfg.dump_frames = (uint32_t)v;
                break;
            }
            case OPT_WIDTH: {
                long v = strtol(optarg, NULL, 10);
                if (v < 64 || v > 16384) {
                    fprintf(stderr, "bgrt-dissolve: invalid --width '%s'\n", optarg);
                    return 2;
                }
                cfg.offline_width = (uint32_t)v;
                break;
            }
            case OPT_HEIGHT: {
                long v = strtol(optarg, NULL, 10);
                if (v < 64 || v > 16384) {
                    fprintf(stderr, "bgrt-dissolve: invalid --height '%s'\n", optarg);
                    return 2;
                }
                cfg.offline_height = (uint32_t)v;
                break;
            }
            case 'h':
                print_usage(argv[0]);
                return 0;
            default:
                print_usage(argv[0]);
                return 2;
        }
    }

    install_signal_handlers();

    int bgrt_status = 1;
    if (!cfg.bmp_path) {
        int sys_x = 0, sys_y = 0;
        (void)read_sysfs_int(cfg.sysfs_dir, "status", &bgrt_status);
        if (!cfg.has_xoffset && read_sysfs_int(cfg.sysfs_dir, "xoffset", &sys_x)) {
            cfg.xoffset = sys_x;
            cfg.has_xoffset = true;
        }
        if (!cfg.has_yoffset && read_sysfs_int(cfg.sysfs_dir, "yoffset", &sys_y)) {
            cfg.yoffset = sys_y;
            cfg.has_yoffset = true;
        }
    }

    bmp_image_t bmp = {0, 0, NULL};
    char default_img_path[512];
    const char *img_path = cfg.bmp_path;
    if (!img_path) {
        snprintf(default_img_path, sizeof(default_img_path), "%s/image", cfg.sysfs_dir);
        img_path = default_img_path;
    }

    if (!load_bmp_file(img_path, &bmp)) {
        if (cfg.bmp_path) {
            fprintf(stderr, "bgrt-dissolve: failed to load BMP '%s'\n", cfg.bmp_path);
            return 1;
        }
        /* No ACPI BGRT present (e.g. DT boot): smoothly fade #000000 -> --bg without stars */
    }

    int rc;
    if (cfg.dump_ppm_dir) {
        rc = run_offline_ppm(&cfg, &bmp, cfg.xoffset, cfg.yoffset);
    } else {
        rc = run_drm_transition(&cfg, &bmp, cfg.xoffset, cfg.yoffset, bgrt_status);
    }

    free_bmp(&bmp);
    return rc;
}
