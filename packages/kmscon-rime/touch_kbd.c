/*
 * kmscon - Native Pixel-Level Frameless Starlight Touch Keyboard
 *
 * SPDX-License-Identifier: MIT
 */

#include <errno.h>
#include <limits.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "conf.h"
#include "shl/log.h"
#include "shl/misc.h"
#include "touch_kbd.h"

#define LOG_SUBSYSTEM "touch_kbd"

#define KBD_ASCII_FIRST 0x21
#define KBD_ASCII_LAST 0x7e
#define KBD_ASCII_COUNT (KBD_ASCII_LAST - KBD_ASCII_FIRST + 1)

/* Bottom-center edge strip height (in logical pixels) to summon when hidden */
#define KBD_EDGE_STRIP_H 24

enum kbd_zone {
	ZONE_QWERTY = 0,
	ZONE_NUMPAD,
	ZONE_COLLAPSE,
};

enum kbd_action {
	ACT_CHAR = 0,
	ACT_SHIFT,
	ACT_SYM,
	ACT_TAB,
	ACT_SPACE,
	ACT_BACKSPACE,
	ACT_ENTER,
	ACT_HIDE,
};

enum kbd_style {
	STYLE_REGULAR = 0,
	STYLE_MODIFIER,
	STYLE_ENTER,
};

struct kbd_slot_def {
	enum kbd_zone zone;
	uint8_t row;
	uint8_t ux; /* 1.0 key unit = 20 */
	uint8_t uw;
	/* Hit-test span within the row (covers half-unit indents on row 1) */
	uint8_t hit_x0;
	uint8_t hit_x1;
	enum kbd_action action;
	enum kbd_style style;
	char ch_norm;
	char ch_shift;
	char ch_sym;
	char ch_sym_shift;
	const char *text_label;
};

static const struct kbd_slot_def kbd_slots[] = {
	/* QWERTY Row 0 (10 keys, total = 200) */
	{ZONE_QWERTY, 0,   0, 20,   0,  20, ACT_CHAR, STYLE_REGULAR, 'q', 'Q', '!', '!', NULL},
	{ZONE_QWERTY, 0,  20, 20,  20,  40, ACT_CHAR, STYLE_REGULAR, 'w', 'W', '@', '@', NULL},
	{ZONE_QWERTY, 0,  40, 20,  40,  60, ACT_CHAR, STYLE_REGULAR, 'e', 'E', '#', '#', NULL},
	{ZONE_QWERTY, 0,  60, 20,  60,  80, ACT_CHAR, STYLE_REGULAR, 'r', 'R', '$', '$', NULL},
	{ZONE_QWERTY, 0,  80, 20,  80, 100, ACT_CHAR, STYLE_REGULAR, 't', 'T', '%', '%', NULL},
	{ZONE_QWERTY, 0, 100, 20, 100, 120, ACT_CHAR, STYLE_REGULAR, 'y', 'Y', '^', '^', NULL},
	{ZONE_QWERTY, 0, 120, 20, 120, 140, ACT_CHAR, STYLE_REGULAR, 'u', 'U', '&', '&', NULL},
	{ZONE_QWERTY, 0, 140, 20, 140, 160, ACT_CHAR, STYLE_REGULAR, 'i', 'I', '*', '*', NULL},
	{ZONE_QWERTY, 0, 160, 20, 160, 180, ACT_CHAR, STYLE_REGULAR, 'o', 'O', '(', '(', NULL},
	{ZONE_QWERTY, 0, 180, 20, 180, 200, ACT_CHAR, STYLE_REGULAR, 'p', 'P', ')', ')', NULL},

	/* QWERTY Row 1 (9 keys centered with 0.5u = 10 indent, total = 200) */
	{ZONE_QWERTY, 1,  10, 20,   0,  30, ACT_CHAR, STYLE_REGULAR, 'a', 'A', '~', '[', NULL},
	{ZONE_QWERTY, 1,  30, 20,  30,  50, ACT_CHAR, STYLE_REGULAR, 's', 'S', '-', ']', NULL},
	{ZONE_QWERTY, 1,  50, 20,  50,  70, ACT_CHAR, STYLE_REGULAR, 'd', 'D', '_', '{', NULL},
	{ZONE_QWERTY, 1,  70, 20,  70,  90, ACT_CHAR, STYLE_REGULAR, 'f', 'F', '+', '}', NULL},
	{ZONE_QWERTY, 1,  90, 20,  90, 110, ACT_CHAR, STYLE_REGULAR, 'g', 'G', '=', '<', NULL},
	{ZONE_QWERTY, 1, 110, 20, 110, 130, ACT_CHAR, STYLE_REGULAR, 'h', 'H', ':', '>', NULL},
	{ZONE_QWERTY, 1, 130, 20, 130, 150, ACT_CHAR, STYLE_REGULAR, 'j', 'J', ';', ':', NULL},
	{ZONE_QWERTY, 1, 150, 20, 150, 170, ACT_CHAR, STYLE_REGULAR, 'k', 'K', '"', ';', NULL},
	{ZONE_QWERTY, 1, 170, 20, 170, 200, ACT_CHAR, STYLE_REGULAR, 'l', 'L', '\'', '~', NULL},

	/* QWERTY Row 2 (Shift 1.5u + 7 keys + Backspace 1.5u, total = 200) */
	{ZONE_QWERTY, 2,   0, 30,   0,  30, ACT_SHIFT,     STYLE_MODIFIER, 0,   0,   0,   0,   NULL},
	{ZONE_QWERTY, 2,  30, 20,  30,  50, ACT_CHAR,      STYLE_REGULAR,  'z', 'Z', '?', '?', NULL},
	{ZONE_QWERTY, 2,  50, 20,  50,  70, ACT_CHAR,      STYLE_REGULAR,  'x', 'X', '/', '/', NULL},
	{ZONE_QWERTY, 2,  70, 20,  70,  90, ACT_CHAR,      STYLE_REGULAR,  'c', 'C', '\\', '\\', NULL},
	{ZONE_QWERTY, 2,  90, 20,  90, 110, ACT_CHAR,      STYLE_REGULAR,  'v', 'V', '|', '|', NULL},
	{ZONE_QWERTY, 2, 110, 20, 110, 130, ACT_CHAR,      STYLE_REGULAR,  'b', 'B', ',', ',', NULL},
	{ZONE_QWERTY, 2, 130, 20, 130, 150, ACT_CHAR,      STYLE_REGULAR,  'n', 'N', '.', '.', NULL},
	{ZONE_QWERTY, 2, 150, 20, 150, 170, ACT_CHAR,      STYLE_REGULAR,  'm', 'M', '`', '`', NULL},
	{ZONE_QWERTY, 2, 170, 30, 170, 200, ACT_BACKSPACE, STYLE_MODIFIER, 0,   0,   0,   0,   NULL},

	/* QWERTY Row 3 (#+= 1.4u, Tab 1.4u, space 4.8u, - 1.2u, / 1.2u, total = 200) */
	{ZONE_QWERTY, 3,   0, 28,   0,  28, ACT_SYM,   STYLE_MODIFIER, 0,   0,   0,   0,   "#+="},
	{ZONE_QWERTY, 3,  28, 28,  28,  56, ACT_TAB,   STYLE_MODIFIER, 0,   0,   0,   0,   "Tab"},
	{ZONE_QWERTY, 3,  56, 96,  56, 152, ACT_SPACE, STYLE_MODIFIER, ' ', ' ', ' ', ' ', "space"},
	{ZONE_QWERTY, 3, 152, 24, 152, 176, ACT_CHAR,  STYLE_REGULAR,  '-', '_', '-', '_', NULL},
	{ZONE_QWERTY, 3, 176, 24, 176, 200, ACT_CHAR,  STYLE_REGULAR,  '/', '/', '/', '/', NULL},

	/* Numpad 3x4 (each row total = 60) */
	{ZONE_NUMPAD, 0,  0, 20,  0, 20, ACT_CHAR,  STYLE_REGULAR, '7', '7', '7', '7', NULL},
	{ZONE_NUMPAD, 0, 20, 20, 20, 40, ACT_CHAR,  STYLE_REGULAR, '8', '8', '8', '8', NULL},
	{ZONE_NUMPAD, 0, 40, 20, 40, 60, ACT_CHAR,  STYLE_REGULAR, '9', '9', '9', '9', NULL},
	{ZONE_NUMPAD, 1,  0, 20,  0, 20, ACT_CHAR,  STYLE_REGULAR, '4', '4', '4', '4', NULL},
	{ZONE_NUMPAD, 1, 20, 20, 20, 40, ACT_CHAR,  STYLE_REGULAR, '5', '5', '5', '5', NULL},
	{ZONE_NUMPAD, 1, 40, 20, 40, 60, ACT_CHAR,  STYLE_REGULAR, '6', '6', '6', '6', NULL},
	{ZONE_NUMPAD, 2,  0, 20,  0, 20, ACT_CHAR,  STYLE_REGULAR, '1', '1', '1', '1', NULL},
	{ZONE_NUMPAD, 2, 20, 20, 20, 40, ACT_CHAR,  STYLE_REGULAR, '2', '2', '2', '2', NULL},
	{ZONE_NUMPAD, 2, 40, 20, 40, 60, ACT_CHAR,  STYLE_REGULAR, '3', '3', '3', '3', NULL},
	{ZONE_NUMPAD, 3,  0, 20,  0, 20, ACT_CHAR,  STYLE_REGULAR, '@', '@', '@', '@', NULL},
	{ZONE_NUMPAD, 3, 20, 20, 20, 40, ACT_CHAR,  STYLE_REGULAR, '0', '0', '0', '0', NULL},
	{ZONE_NUMPAD, 3, 40, 20, 40, 60, ACT_ENTER, STYLE_ENTER,   0,   0,   0,   0,   NULL},

	/* Top-right quiet collapse chevron */
	{ZONE_COLLAPSE, 0, 0, 0, 0, 0, ACT_HIDE, STYLE_MODIFIER, 0, 0, 0, 0, NULL},
};

#define KBD_SLOT_COUNT (sizeof(kbd_slots) / sizeof(kbd_slots[0]))

struct kbd_rgb {
	uint8_t r;
	uint8_t g;
	uint8_t b;
};

struct kbd_layout {
	unsigned int lw;
	unsigned int kh;
	int pad_x;
	int pad_top;
	int pad_bot;
	int grid_h;
	int row_h;
	int qwerty_x0;
	int qwerty_w;
	int sep_x;
	int num_x0;
	int num_w;
	int chev_x0;
	int chev_y0;
	int chev_x1;
	int chev_y1;
};

struct kbd_rect {
	int x0;
	int y0;
	int w;
	int h;
	int cx;
	int cy;
};

struct kbd_seg {
	int x0; /* fixed-point 1/16 px relative to icon center */
	int y0;
	int x1;
	int y1;
};

struct kmscon_touch_kbd {
	const struct kmscon_conf_t *conf;
	kmscon_touch_kbd_key_cb key_cb;
	kmscon_touch_kbd_redraw_cb redraw_cb;
	void *cb_data;

	bool visible;
	bool shift_active;
	bool sym_active;

	bool has_custom_chord;
	uint8_t chord_left[3];
	uint8_t chord_mid[3];
	uint8_t chord_right[3];

	bool tracking_touch;
	int pressed_key;

	bool edge_tap_pending;
	int32_t edge_start_x;
	int32_t edge_start_y;

	struct kmscon_font *font;
	unsigned int font_px;
	int ink_mid_y;
	struct kmscon_glyph *ascii_glyphs[KBD_ASCII_COUNT];

	uint32_t *pixels;
	size_t pixels_cap;

	/* Frame cache key */
	bool cache_valid;
	unsigned int cache_lw;
	unsigned int cache_kh;
	uint8_t cache_bg[3];
	uint8_t cache_fg[3];
	uint8_t cache_chord[9];
	int cache_pressed;
	bool cache_shift;
	bool cache_sym;
};

static inline unsigned int clamp_u(unsigned int v, unsigned int lo, unsigned int hi)
{
	if (v < lo)
		return lo;
	if (v > hi)
		return hi;
	return v;
}

static inline int clamp_i(int v, int lo, int hi)
{
	if (v < lo)
		return lo;
	if (v > hi)
		return hi;
	return v;
}

static inline uint32_t pack_xrgb(struct kbd_rgb c)
{
	return ((uint32_t)c.r << 16) | ((uint32_t)c.g << 8) | (uint32_t)c.b;
}

static inline struct kbd_rgb unpack_xrgb(uint32_t p)
{
	struct kbd_rgb c = {
		.r = (uint8_t)((p >> 16) & 0xff),
		.g = (uint8_t)((p >> 8) & 0xff),
		.b = (uint8_t)(p & 0xff),
	};
	return c;
}

static inline uint8_t blend_u8(uint8_t base, uint8_t over, unsigned int alpha)
{
	unsigned int t = (unsigned int)over * alpha + (unsigned int)base * (255u - alpha) + 0x80u;
	return (uint8_t)((t + (t >> 8)) >> 8);
}

static inline struct kbd_rgb mix_rgb(struct kbd_rgb a, struct kbd_rgb b, unsigned int alpha)
{
	struct kbd_rgb out = {
		.r = blend_u8(a.r, b.r, alpha),
		.g = blend_u8(a.g, b.g, alpha),
		.b = blend_u8(a.b, b.b, alpha),
	};
	return out;
}

static inline void blend_pixel(uint32_t *dst, struct kbd_rgb col, unsigned int alpha)
{
	struct kbd_rgb cur;

	if (alpha == 0)
		return;
	if (alpha >= 255) {
		*dst = pack_xrgb(col);
		return;
	}
	cur = unpack_xrgb(*dst);
	*dst = pack_xrgb(mix_rgb(cur, col, alpha));
}

/* Smoothstep on t in [0..1024] -> [0..1024] */
static inline unsigned int smoothstep_q10(unsigned int t)
{
	uint64_t t2;

	if (t >= 1024)
		return 1024;
	t2 = (uint64_t)t * t;
	return (unsigned int)((t2 * (3072u - 2u * t)) >> 20);
}

unsigned int kmscon_touch_kbd_height(unsigned int logical_height)
{
	unsigned int kh;

	if (!logical_height)
		return 0;
	/* Match fcitx5-hotaru's 4-row thumb ergonomics (~30% of panel height,
	 * e.g. 480px on GPD Pocket 4's 2560x1600 HiDPI panel, ~110px per row). */
	kh = clamp_u((logical_height * 30u) / 100u, 180u, 640u);
	if (kh > logical_height)
		kh = logical_height;
	return kh;
}

static void compute_layout(unsigned int lw, unsigned int kh, struct kbd_layout *L)
{
	int avail_w;

	L->lw = lw;
	L->kh = kh;
	L->pad_x = max(8, (int)((lw * 25u) / 1000u));
	L->pad_top = clamp_i((int)((kh * 10u) / 100u), 18, 52);
	L->pad_bot = clamp_i((int)((kh * 5u) / 100u), 8, 26);
	if (L->pad_top + L->pad_bot + 40 > (int)kh) {
		L->pad_top = (int)kh / 8;
		L->pad_bot = (int)kh / 16;
	}
	L->grid_h = max(4, (int)kh - L->pad_top - L->pad_bot);
	L->row_h = max(1, L->grid_h / 4);

	avail_w = max(40, (int)lw - 2 * L->pad_x);
	L->qwerty_x0 = L->pad_x;
	L->qwerty_w = (avail_w * 72) / 100;
	int gap_w = max(8, (avail_w * 3) / 100);
	L->sep_x = L->qwerty_x0 + L->qwerty_w + gap_w / 2;
	L->num_x0 = L->qwerty_x0 + L->qwerty_w + gap_w;
	L->num_w = max(24, ((int)lw - L->pad_x) - L->num_x0);

	/* Quiet collapse chevron tucked in the top-right header margin */
	int chev_w = clamp_i((int)(lw / 22u), 44, 84);
	L->chev_x1 = (int)lw;
	L->chev_x0 = max(0, (int)lw - chev_w);
	L->chev_y0 = 0;
	L->chev_y1 = L->pad_top + L->row_h / 5;
}

static struct kbd_rect slot_rect(const struct kbd_layout *L, size_t idx, bool for_hit)
{
	const struct kbd_slot_def *s = &kbd_slots[idx];
	struct kbd_rect r = {0};

	if (s->zone == ZONE_COLLAPSE) {
		r.x0 = L->chev_x0;
		r.y0 = L->chev_y0;
		r.w = L->chev_x1 - L->chev_x0;
		r.h = L->chev_y1 - L->chev_y0;
		r.cx = (int)L->lw - max(L->pad_x / 2 + 16, 26);
		r.cy = max(10, L->pad_top / 2 + 2);
		return r;
	}

	int zone_x0 = (s->zone == ZONE_QWERTY) ? L->qwerty_x0 : L->num_x0;
	int zone_w = (s->zone == ZONE_QWERTY) ? L->qwerty_w : L->num_w;
	int units = (s->zone == ZONE_QWERTY) ? 200 : 60;

	uint8_t u0 = for_hit ? s->hit_x0 : s->ux;
	uint8_t u1 = for_hit ? s->hit_x1 : (uint8_t)(s->ux + s->uw);

	int x0 = zone_x0 + (zone_w * (int)u0) / units;
	int x1 = zone_x0 + (zone_w * (int)u1) / units;
	int y0 = L->pad_top + (int)s->row * L->row_h;
	int y1 = (s->row == 3) ? (L->pad_top + L->grid_h) : (y0 + L->row_h);

	/* Visual center always uses the true visual slot, not expanded hit padding */
	int vx0 = zone_x0 + (zone_w * (int)s->ux) / units;
	int vx1 = zone_x0 + (zone_w * (int)(s->ux + s->uw)) / units;

	r.x0 = x0;
	r.y0 = y0;
	r.w = max(1, x1 - x0);
	r.h = max(1, y1 - y0);
	r.cx = (vx0 + vx1) / 2;
	r.cy = (y0 + y1) / 2;
	return r;
}

static int hit_test_key(const struct kbd_layout *L, int x, int y)
{
	if (x < 0 || x >= (int)L->lw || y < 0 || y >= (int)L->kh)
		return -1;

	/* Check top-right collapse chevron first so it wins its corner cleanly */
	struct kbd_rect cr = slot_rect(L, KBD_SLOT_COUNT - 1, true);
	if (x >= cr.x0 && x < cr.x0 + cr.w && y >= cr.y0 && y < cr.y0 + cr.h)
		return (int)(KBD_SLOT_COUNT - 1);

	for (size_t i = 0; i < KBD_SLOT_COUNT - 1; ++i) {
		struct kbd_rect r = slot_rect(L, i, true);
		/* Extend top/bottom row hit boxes slightly into vertical padding */
		int hy0 = (kbd_slots[i].row == 0) ? max(0, r.y0 - L->pad_top / 2) : r.y0;
		int hy1 = (kbd_slots[i].row == 3) ? (int)L->kh : (r.y0 + r.h);
		if (x >= r.x0 && x < r.x0 + r.w && y >= hy0 && y < hy1)
			return (int)i;
	}

	return -1;
}

static void resolve_chord(const struct kmscon_touch_kbd *kbd, struct kbd_rgb *c_left,
			  struct kbd_rgb *c_mid, struct kbd_rgb *c_right)
{
	if (kbd->has_custom_chord) {
		*c_left = (struct kbd_rgb){kbd->chord_left[0], kbd->chord_left[1],
					   kbd->chord_left[2]};
		*c_mid = (struct kbd_rgb){kbd->chord_mid[0], kbd->chord_mid[1], kbd->chord_mid[2]};
		*c_right = (struct kbd_rgb){kbd->chord_right[0], kbd->chord_right[1],
					    kbd->chord_right[2]};
		return;
	}

	if (kbd->conf) {
		const uint8_t *m = kbd->conf->custom_palette[TSM_COLOR_MAGENTA];
		const uint8_t *lm = kbd->conf->custom_palette[TSM_COLOR_LIGHT_MAGENTA];
		const uint8_t *cy = kbd->conf->custom_palette[TSM_COLOR_CYAN];
		/* Use custom_palette if populated (non-zero) */
		if ((m[0] | m[1] | m[2] | lm[0] | lm[1] | lm[2] | cy[0] | cy[1] | cy[2]) != 0) {
			*c_left = (struct kbd_rgb){m[0], m[1], m[2]};
			*c_mid = (struct kbd_rgb){lm[0], lm[1], lm[2]};
			*c_right = (struct kbd_rgb){cy[0], cy[1], cy[2]};
			return;
		}
	}

	/* Soft starlight plum/sakura/ice fallback */
	*c_left = (struct kbd_rgb){204, 132, 190};
	*c_mid = (struct kbd_rgb){238, 174, 218};
	*c_right = (struct kbd_rgb){142, 210, 228};
}

static inline struct kbd_rgb chord_at(struct kbd_rgb c_left, struct kbd_rgb c_mid,
				      struct kbd_rgb c_right, unsigned int x, unsigned int lw)
{
	unsigned int half;

	if (lw <= 2)
		return c_mid;
	half = lw / 2u;
	if (x <= half) {
		unsigned int a = (x * 255u) / max(1u, half);
		return mix_rgb(c_left, c_mid, a);
	} else {
		unsigned int rem = lw - 1u - half;
		unsigned int a = ((x - half) * 255u) / max(1u, rem);
		return mix_rgb(c_mid, c_right, a);
	}
}

static void clear_glyph_cache(struct kmscon_touch_kbd *kbd)
{
	for (size_t i = 0; i < KBD_ASCII_COUNT; ++i) {
		free(kbd->ascii_glyphs[i]);
		kbd->ascii_glyphs[i] = NULL;
	}
	if (kbd->font) {
		kmscon_font_unref(kbd->font);
		kbd->font = NULL;
	}
	kbd->font_px = 0;
}

static void ensure_font(struct kmscon_touch_kbd *kbd, unsigned int kh)
{
	unsigned int want_px = clamp_u(kh / 15u, 16u, 36u);
	const char *fname = (kbd->conf && kbd->conf->font_name) ? kbd->conf->font_name
								: KMSCON_FONT_DEFAULT_NAME;
	const char *feng = (kbd->conf && kbd->conf->font_engine) ? kbd->conf->font_engine : NULL;
	struct kmscon_font *font = NULL;
	struct kmscon_font_attr fattr = {0};

	if (kbd->font && kbd->font_px == want_px)
		return;

	if (kmscon_font_find(&font, fname, want_px, feng) != 0) {
		if (kmscon_font_find(&font, KMSCON_FONT_DEFAULT_NAME, want_px, NULL) != 0)
			return;
	}

	clear_glyph_cache(kbd);
	kbd->font = font;
	kbd->font_px = want_px;
	kbd->ink_mid_y = (int)font->height / 2;

	/* Measure 'H' ink bounds so labels sit at true optical center */
	struct kmscon_glyph *hg = kmscon_font_render(font, &fattr, 'H');
	if (hg) {
		int min_y = (int)hg->buf.height;
		int max_y = -1;
		for (unsigned int y = 0; y < hg->buf.height; ++y) {
			const uint8_t *row = &hg->buf.data[y * hg->buf.width];
			for (unsigned int x = 0; x < hg->buf.width; ++x) {
				if (row[x] > 24) {
					if ((int)y < min_y)
						min_y = (int)y;
					if ((int)y > max_y)
						max_y = (int)y;
				}
			}
		}
		if (max_y >= min_y)
			kbd->ink_mid_y = (min_y + max_y + 1) / 2;
		kbd->ascii_glyphs['H' - KBD_ASCII_FIRST] = hg;
	}
}

static const struct kmscon_glyph *get_ascii_glyph(struct kmscon_touch_kbd *kbd, char ch)
{
	unsigned char uc = (unsigned char)ch;
	struct kmscon_font_attr fattr = {0};

	if (!kbd->font || uc < KBD_ASCII_FIRST || uc > KBD_ASCII_LAST)
		return NULL;

	size_t idx = (size_t)(uc - KBD_ASCII_FIRST);
	if (!kbd->ascii_glyphs[idx])
		kbd->ascii_glyphs[idx] = kmscon_font_render(kbd->font, &fattr, uc);
	return kbd->ascii_glyphs[idx];
}

static void draw_glyph_alpha(uint32_t *buf, unsigned int bw, unsigned int bh,
			     const struct kmscon_glyph *g, int x0, int y0, struct kbd_rgb col,
			     unsigned int opacity)
{
	if (!g)
		return;

	for (unsigned int gy = 0; gy < g->buf.height; ++gy) {
		int py = y0 + (int)gy;
		if (py < 0 || py >= (int)bh)
			continue;
		const uint8_t *srow = &g->buf.data[gy * g->buf.width];
		uint32_t *drow = &buf[(size_t)py * bw];
		for (unsigned int gx = 0; gx < g->buf.width; ++gx) {
			uint8_t cov = srow[gx];
			if (!cov)
				continue;
			int px = x0 + (int)gx;
			if (px < 0 || px >= (int)bw)
				continue;
			unsigned int a = ((unsigned int)cov * opacity + 0x80u) >> 8;
			blend_pixel(&drow[px], col, a);
		}
	}
}

static void draw_text_centered(struct kmscon_touch_kbd *kbd, uint32_t *buf, unsigned int bw,
			       unsigned int bh, int cx, int cy, const char *str, struct kbd_rgb col,
			       unsigned int opacity)
{
	size_t len;
	int total_w = 0;
	int tracking = 0;
	const struct kmscon_glyph *gs[16];

	if (!kbd->font || !str || !*str)
		return;

	len = strlen(str);
	if (len > 16)
		len = 16;

	/* Subtle +1px letter-spacing on multi-letter words ("space", "Tab") */
	if (len >= 3 && str[1] != ' ')
		tracking = 1;

	for (size_t i = 0; i < len; ++i) {
		if (str[i] == ' ') {
			gs[i] = NULL;
			total_w += (int)(kbd->font->width * 2u) / 3;
		} else {
			gs[i] = get_ascii_glyph(kbd, str[i]);
			total_w += gs[i] ? (int)gs[i]->buf.width : (int)kbd->font->width;
		}
		if (i + 1 < len)
			total_w += tracking;
	}

	int x = cx - total_w / 2;
	int y = cy - kbd->ink_mid_y;

	for (size_t i = 0; i < len; ++i) {
		if (!gs[i]) {
			x += (int)(kbd->font->width * 2u) / 3 + tracking;
			continue;
		}
		draw_glyph_alpha(buf, bw, bh, gs[i], x, y, col, opacity);
		x += (int)gs[i]->buf.width + tracking;
	}
}

/*
 * 4x4 MSAA union-of-capsules vector icon renderer (zero joint overdraw).
 * Segment coordinates and stroke radius are in 1/16th pixel units relative to (cx, cy).
 */
static void draw_vector_icon(uint32_t *buf, unsigned int bw, unsigned int bh, int cx, int cy,
			     const struct kbd_seg *segs, size_t n_segs, int radius_q4,
			     struct kbd_rgb col, unsigned int opacity)
{
	int min_x = INT_MAX, min_y = INT_MAX;
	int max_x = INT_MIN, max_y = INT_MIN;
	int64_t r2 = (int64_t)radius_q4 * radius_q4;

	for (size_t i = 0; i < n_segs; ++i) {
		min_x = min(min_x, min(segs[i].x0, segs[i].x1) - radius_q4 - 16);
		max_x = max(max_x, max(segs[i].x0, segs[i].x1) + radius_q4 + 16);
		min_y = min(min_y, min(segs[i].y0, segs[i].y1) - radius_q4 - 16);
		max_y = max(max_y, max(segs[i].y0, segs[i].y1) + radius_q4 + 16);
	}

	int px0 = max(0, cx + (min_x >> 4));
	int px1 = min((int)bw - 1, cx + (max_x >> 4) + 1);
	int py0 = max(0, cy + (min_y >> 4));
	int py1 = min((int)bh - 1, cy + (max_y >> 4) + 1);

	for (int py = py0; py <= py1; ++py) {
		uint32_t *drow = &buf[(size_t)py * bw];
		for (int px = px0; px <= px1; ++px) {
			unsigned int hits = 0;
			for (int sy = 0; sy < 4; ++sy) {
				int qy = ((py - cy) << 4) + (sy * 4 + 2);
				for (int sx = 0; sx < 4; ++sx) {
					int qx = ((px - cx) << 4) + (sx * 4 + 2);
					for (size_t k = 0; k < n_segs; ++k) {
						int64_t vx = segs[k].x1 - segs[k].x0;
						int64_t vy = segs[k].y1 - segs[k].y0;
						int64_t wx = qx - segs[k].x0;
						int64_t wy = qy - segs[k].y0;
						int64_t len2 = vx * vx + vy * vy;
						int64_t dx, dy;

						if (len2 <= 0) {
							dx = wx;
							dy = wy;
						} else {
							int64_t dot = wx * vx + wy * vy;
							if (dot <= 0) {
								dx = wx;
								dy = wy;
							} else if (dot >= len2) {
								dx = qx - segs[k].x1;
								dy = qy - segs[k].y1;
							} else {
								int64_t proj_x = segs[k].x0 +
										 (dot * vx) / len2;
								int64_t proj_y = segs[k].y0 +
										 (dot * vy) / len2;
								dx = qx - proj_x;
								dy = qy - proj_y;
							}
						}
						if (dx * dx + dy * dy <= r2) {
							++hits;
							break;
						}
					}
				}
			}
			if (hits) {
				unsigned int a = (opacity * hits + 8u) >> 4;
				blend_pixel(&drow[px], col, a);
			}
		}
	}
}

static void draw_icon_action(uint32_t *buf, unsigned int bw, unsigned int bh, int cx, int cy,
			     unsigned int font_px, enum kbd_action act, struct kbd_rgb col,
			     unsigned int opacity)
{
	/* Scale s in 1/16th pixel units */
	int s = clamp_i((int)font_px * 7, 104, 256);
	int rad = clamp_i((int)font_px * 13 / 12, 13, 36);

	switch (act) {
	case ACT_SHIFT: {
		int top = -s;
		int wing_y = 0;
		int wing_x = (s * 95) / 100;
		int stem_x = (s * 42) / 100;
		int bot = (s * 85) / 100;
		const struct kbd_seg segs[] = {
			{0, top, -wing_x, wing_y},
			{-wing_x, wing_y, -stem_x, wing_y},
			{-stem_x, wing_y, -stem_x, bot},
			{-stem_x, bot, stem_x, bot},
			{stem_x, bot, stem_x, wing_y},
			{stem_x, wing_y, wing_x, wing_y},
			{wing_x, wing_y, 0, top},
		};
		draw_vector_icon(buf, bw, bh, cx, cy, segs, 7, rad, col, opacity);
		break;
	}
	case ACT_BACKSPACE: {
		int lx = -(s * 122) / 100;
		int shx = -(s * 50) / 100;
		int rx = (s * 114) / 100;
		int ty = -(s * 76) / 100;
		int by = (s * 76) / 100;
		int xcx = (s * 34) / 100;
		int xr = (s * 34) / 100;
		const struct kbd_seg segs[] = {
			{lx, 0, shx, ty},
			{shx, ty, rx, ty},
			{rx, ty, rx, by},
			{rx, by, shx, by},
			{shx, by, lx, 0},
			{xcx - xr, -xr, xcx + xr, xr},
			{xcx - xr, xr, xcx + xr, -xr},
		};
		draw_vector_icon(buf, bw, bh, cx, cy, segs, 7, rad, col, opacity);
		break;
	}
	case ACT_ENTER: {
		int rx = (s * 96) / 100;
		int lx = -(s * 96) / 100;
		int ty = -(s * 76) / 100;
		int my = (s * 24) / 100;
		int aw = (s * 48) / 100;
		const struct kbd_seg segs[] = {
			{rx, ty, rx, my},
			{rx, my, lx, my},
			{lx, my, lx + aw, my - aw},
			{lx, my, lx + aw, my + aw},
		};
		draw_vector_icon(buf, bw, bh, cx, cy, segs, 4, rad + 2, col, opacity);
		break;
	}
	case ACT_HIDE: {
		int wx = (s * 80) / 100;
		int y0 = -(s * 26) / 100;
		int y1 = (s * 32) / 100;
		const struct kbd_seg segs[] = {
			{-wx, y0, 0, y1},
			{0, y1, wx, y0},
		};
		draw_vector_icon(buf, bw, bh, cx, cy, segs, 2, max(12, rad - 2), col, opacity);
		break;
	}
	default:
		break;
	}
}

static void draw_elliptical_glow(uint32_t *buf, unsigned int bw, unsigned int bh, int cx, int cy,
				 int rx, int ry, struct kbd_rgb col, unsigned int peak_alpha)
{
	if (rx <= 0 || ry <= 0 || !peak_alpha)
		return;

	int x0 = max(0, cx - rx);
	int x1 = min((int)bw - 1, cx + rx);
	int y0 = max(0, cy - ry);
	int y1 = min((int)bh - 1, cy + ry);
	int64_t rx2 = (int64_t)rx * rx;
	int64_t ry2 = (int64_t)ry * ry;

	for (int y = y0; y <= y1; ++y) {
		int64_t dy = y - cy;
		uint64_t uy = (uint64_t)((dy * dy * 1024) / ry2);
		if (uy >= 1024)
			continue;
		uint32_t *drow = &buf[(size_t)y * bw];
		for (int x = x0; x <= x1; ++x) {
			int64_t dx = x - cx;
			uint64_t u = uy + (uint64_t)((dx * dx * 1024) / rx2);
			if (u >= 1024)
				continue;
			/* Smooth C1 bell falloff: (1 - r^2)^2 */
			unsigned int t = (unsigned int)(1024u - u);
			unsigned int falloff = (t * t) >> 10;
			unsigned int a = (peak_alpha * falloff + 512u) >> 10;
			if (a)
				blend_pixel(&drow[x], col, a);
		}
	}
}

static void draw_underline_bar(uint32_t *buf, unsigned int bw, unsigned int bh, int cx, int uy,
			       int bar_w, int thickness, struct kbd_rgb col,
			       unsigned int peak_alpha)
{
	int half = max(6, bar_w / 2);
	int feather = max(3, half * 28 / 100);
	int x0 = max(0, cx - half);
	int x1 = min((int)bw - 1, cx + half);

	for (int x = x0; x <= x1; ++x) {
		int dist_edge = half - abs(x - cx);
		unsigned int h_scale = 1024u;
		if (dist_edge < feather)
			h_scale = smoothstep_q10((unsigned int)((dist_edge * 1024) / feather));
		unsigned int a_main = (peak_alpha * h_scale + 512u) >> 10;
		if (!a_main)
			continue;

		for (int dy = 0; dy < thickness; ++dy) {
			int py = uy + dy;
			if (py >= 0 && py < (int)bh)
				blend_pixel(&buf[(size_t)py * bw + (size_t)x], col, a_main);
		}
		/* Subtle 1px vertical halo above and below for a feathered luminous filament */
		unsigned int a_halo = a_main / 5u;
		if (a_halo) {
			if (uy - 1 >= 0 && uy - 1 < (int)bh)
				blend_pixel(&buf[(size_t)(uy - 1) * bw + (size_t)x], col, a_halo);
			if (uy + thickness >= 0 && uy + thickness < (int)bh)
				blend_pixel(&buf[(size_t)(uy + thickness) * bw + (size_t)x], col,
					    a_halo);
		}
	}
}

static char slot_active_char(const struct kmscon_touch_kbd *kbd, const struct kbd_slot_def *s)
{
	if (kbd->sym_active)
		return kbd->shift_active ? s->ch_sym_shift : s->ch_sym;
	return kbd->shift_active ? s->ch_shift : s->ch_norm;
}

int kmscon_touch_kbd_new(struct kmscon_touch_kbd **out, const struct kmscon_conf_t *conf,
			 kmscon_touch_kbd_key_cb key_cb, kmscon_touch_kbd_redraw_cb redraw_cb,
			 void *data)
{
	struct kmscon_touch_kbd *kbd;

	if (!out)
		return -EINVAL;

	kbd = calloc(1, sizeof(*kbd));
	if (!kbd)
		return -ENOMEM;

	kbd->conf = conf;
	kbd->key_cb = key_cb;
	kbd->redraw_cb = redraw_cb;
	kbd->cb_data = data;
	kbd->pressed_key = -1;

	*out = kbd;
	return 0;
}

void kmscon_touch_kbd_free(struct kmscon_touch_kbd *kbd)
{
	if (!kbd)
		return;
	clear_glyph_cache(kbd);
	free(kbd->pixels);
	free(kbd);
}

void kmscon_touch_kbd_reset(struct kmscon_touch_kbd *kbd)
{
	if (!kbd)
		return;
	kbd->visible = false;
	kbd->shift_active = false;
	kbd->sym_active = false;
	kbd->tracking_touch = false;
	kbd->pressed_key = -1;
	kbd->edge_tap_pending = false;
	kbd->cache_valid = false;
}

bool kmscon_touch_kbd_is_visible(const struct kmscon_touch_kbd *kbd)
{
	return kbd && kbd->visible;
}

void kmscon_touch_kbd_set_visible(struct kmscon_touch_kbd *kbd, bool visible)
{
	if (!kbd || kbd->visible == visible)
		return;

	kbd->visible = visible;
	kbd->tracking_touch = false;
	kbd->pressed_key = -1;
	kbd->edge_tap_pending = false;
	if (!visible) {
		kbd->shift_active = false;
		kbd->sym_active = false;
	}
	kbd->cache_valid = false;
}

void kmscon_touch_kbd_toggle(struct kmscon_touch_kbd *kbd)
{
	if (!kbd)
		return;
	kmscon_touch_kbd_set_visible(kbd, !kbd->visible);
}

void kmscon_touch_kbd_set_chord(struct kmscon_touch_kbd *kbd, const uint8_t c_left[3],
				const uint8_t c_mid[3], const uint8_t c_right[3])
{
	if (!kbd || !c_left || !c_mid || !c_right)
		return;

	memcpy(kbd->chord_left, c_left, 3);
	memcpy(kbd->chord_mid, c_mid, 3);
	memcpy(kbd->chord_right, c_right, 3);
	kbd->has_custom_chord = true;
	kbd->cache_valid = false;
}

static void activate_slot(struct kmscon_touch_kbd *kbd, int idx)
{
	const struct kbd_slot_def *s;

	if (idx < 0 || (size_t)idx >= KBD_SLOT_COUNT)
		return;

	s = &kbd_slots[idx];
	switch (s->action) {
	case ACT_HIDE:
		kmscon_touch_kbd_set_visible(kbd, false);
		break;
	case ACT_SHIFT:
		kbd->shift_active = !kbd->shift_active;
		kbd->cache_valid = false;
		break;
	case ACT_SYM:
		kbd->sym_active = !kbd->sym_active;
		kbd->shift_active = false;
		kbd->cache_valid = false;
		break;
	case ACT_TAB:
		if (kbd->key_cb)
			kbd->key_cb(KMSCON_TOUCH_KEY_TAB, '\t', kbd->cb_data);
		break;
	case ACT_BACKSPACE:
		if (kbd->key_cb)
			kbd->key_cb(KMSCON_TOUCH_KEY_BACKSPACE, 0x7f, kbd->cb_data);
		break;
	case ACT_ENTER:
		if (kbd->key_cb)
			kbd->key_cb(KMSCON_TOUCH_KEY_ENTER, '\r', kbd->cb_data);
		break;
	case ACT_SPACE:
	case ACT_CHAR: {
		char ch = (s->action == ACT_SPACE) ? ' ' : slot_active_char(kbd, s);
		/* One-shot Shift automatically releases after emitting a character */
		if (kbd->shift_active) {
			kbd->shift_active = false;
			kbd->cache_valid = false;
		}
		if (ch && kbd->key_cb)
			kbd->key_cb(KMSCON_TOUCH_KEY_CHAR, (uint8_t)ch, kbd->cb_data);
		break;
	}
	}
}

bool kmscon_touch_kbd_pointer_event(struct kmscon_touch_kbd *kbd,
				    const struct input_pointer_event *ev, unsigned int lw,
				    unsigned int lh)
{
	if (!kbd || !ev || !ev->touch || !lw || !lh)
		return false;

	if (ev->event != POINTER_MOVED && ev->event != POINTER_BUTTON)
		return false;

	int32_t lx = ev->pointer_x;
	int32_t ly = ev->pointer_y;

	/* Closed state: bottom-center 24px edge strip tap summons the keyboard */
	if (!kbd->visible) {
		int32_t x_min = (int32_t)(lw / 4u);
		int32_t x_max = (int32_t)((lw * 3u) / 4u);
		int32_t y_min = (int32_t)lh - KBD_EDGE_STRIP_H;

		if (ev->event == POINTER_BUTTON && ev->pressed && ev->button == 0) {
			if (ly >= y_min && lx >= x_min && lx <= x_max) {
				kbd->edge_tap_pending = true;
				kbd->edge_start_x = lx;
				kbd->edge_start_y = ly;
				return true;
			}
			return false;
		}
		if (kbd->edge_tap_pending) {
			if (ev->event == POINTER_MOVED) {
				if (abs(lx - kbd->edge_start_x) > (int32_t)(lw / 4u) ||
				    ly < (int32_t)lh - 96)
					kbd->edge_tap_pending = false;
				return true;
			}
			if (ev->event == POINTER_BUTTON && !ev->pressed && ev->button == 0) {
				kbd->edge_tap_pending = false;
				if (ly >= (int32_t)lh - 96 && lx >= (int32_t)(lw / 5u) &&
				    lx <= (int32_t)((lw * 4u) / 5u)) {
					kmscon_touch_kbd_set_visible(kbd, true);
					if (kbd->redraw_cb)
						kbd->redraw_cb(kbd->cb_data);
				}
				return true;
			}
		}
		return false;
	}

	/* Visible state */
	unsigned int kh = kmscon_touch_kbd_height(lh);
	int32_t kbd_y0 = (int32_t)(lh - kh);
	struct kbd_layout L;
	compute_layout(lw, kh, &L);

	if (ev->event == POINTER_BUTTON && ev->button == 0) {
		if (ev->pressed) {
			if (ly < kbd_y0)
				return false;
			kbd->tracking_touch = true;
			int hit = hit_test_key(&L, lx, ly - kbd_y0);
			if (hit != kbd->pressed_key) {
				kbd->pressed_key = hit;
				kbd->cache_valid = false;
				if (kbd->redraw_cb)
					kbd->redraw_cb(kbd->cb_data);
			}
			return true;
		} else {
			if (!kbd->tracking_touch)
				return ly >= kbd_y0;
			int released_key = (ly >= kbd_y0) ? kbd->pressed_key : -1;
			kbd->tracking_touch = false;
			kbd->pressed_key = -1;
			kbd->cache_valid = false;
			if (released_key >= 0)
				activate_slot(kbd, released_key);
			if (kbd->redraw_cb)
				kbd->redraw_cb(kbd->cb_data);
			return true;
		}
	}

	if (ev->event == POINTER_MOVED) {
		if (kbd->tracking_touch) {
			/* Drag across keys updates live; sliding out cancels active key */
			int hit = (ly >= kbd_y0) ? hit_test_key(&L, lx, ly - kbd_y0) : -1;
			if (hit != kbd->pressed_key) {
				kbd->pressed_key = hit;
				kbd->cache_valid = false;
			}
			return true;
		}
		return ly >= kbd_y0;
	}

	return false;
}

int kmscon_touch_kbd_render_buffer(struct kmscon_touch_kbd *kbd, unsigned int lw, unsigned int lh,
				   const struct tsm_screen_attr *attr, const uint32_t **pixels_out,
				   unsigned int *kh_out)
{
	struct kbd_rgb bg, fg, c_left, c_mid, c_right;
	unsigned int kh;
	size_t need;

	if (!kbd || !attr || !lw || !lh || !pixels_out || !kh_out)
		return -EINVAL;

	kh = kmscon_touch_kbd_height(lh);
	if (!kh)
		return -EINVAL;

	need = (size_t)lw * kh;
	if (need > kbd->pixels_cap) {
		uint32_t *nbuf = realloc(kbd->pixels, need * sizeof(*nbuf));
		if (!nbuf)
			return -ENOMEM;
		kbd->pixels = nbuf;
		kbd->pixels_cap = need;
		kbd->cache_valid = false;
	}

	bg = (struct kbd_rgb){attr->br, attr->bg, attr->bb};
	fg = (struct kbd_rgb){attr->fr, attr->fg, attr->fb};
	if ((fg.r | fg.g | fg.b) == 0 && (bg.r | bg.g | bg.b) == 0)
		fg = (struct kbd_rgb){228, 224, 232};

	resolve_chord(kbd, &c_left, &c_mid, &c_right);
	uint8_t chord_sig[9] = {
		c_left.r,  c_left.g,  c_left.b,
		c_mid.r,   c_mid.g,   c_mid.b,
		c_right.r, c_right.g, c_right.b,
	};

	if (kbd->cache_valid && kbd->cache_lw == lw && kbd->cache_kh == kh &&
	    kbd->cache_bg[0] == bg.r && kbd->cache_bg[1] == bg.g && kbd->cache_bg[2] == bg.b &&
	    kbd->cache_fg[0] == fg.r && kbd->cache_fg[1] == fg.g && kbd->cache_fg[2] == fg.b &&
	    memcmp(kbd->cache_chord, chord_sig, sizeof(chord_sig)) == 0 &&
	    kbd->cache_pressed == kbd->pressed_key && kbd->cache_shift == kbd->shift_active &&
	    kbd->cache_sym == kbd->sym_active) {
		*pixels_out = kbd->pixels;
		*kh_out = kh;
		return 0;
	}

	ensure_font(kbd, kh);

	struct kbd_layout L;
	compute_layout(lw, kh, &L);

	/* 1. Pure negative-space surface matching active terminal background */
	uint32_t bg_px = pack_xrgb(bg);
	for (size_t i = 0; i < need; ++i)
		kbd->pixels[i] = bg_px;

	/* 2. Top 1px horizontal starlight gradient hairline along ly = 0 (~42% opacity,
	 *    fading smoothly to 0 across outer 6% left/right margins) */
	unsigned int margin_fade = max(1u, (lw * 6u) / 100u);
	for (unsigned int x = 0; x < lw; ++x) {
		unsigned int edge = min(x, lw - 1u - x);
		unsigned int scale = 1024u;
		if (edge < margin_fade)
			scale = smoothstep_q10((edge * 1024u) / margin_fade);
		unsigned int alpha = (107u * scale + 512u) >> 10; /* 107 / 255 ~= 42% */
		if (alpha) {
			struct kbd_rgb hc = chord_at(c_left, c_mid, c_right, x, lw);
			blend_pixel(&kbd->pixels[x], hc, alpha);
		}
	}

	/* 3. Subtle 1px vertical hairline separating QWERTY deck and 3x4 numpad (~18% opacity,
	 *    faded smoothly at top and bottom) */
	if (L.sep_x >= 0 && L.sep_x < (int)lw) {
		int vy0 = L.pad_top / 2;
		int vy1 = (int)kh - max(4, L.pad_bot / 2);
		int vspan = max(1, vy1 - vy0);
		int vfade = max(1, (vspan * 22) / 100);
		struct kbd_rgb sc = chord_at(c_left, c_mid, c_right, (unsigned int)L.sep_x, lw);

		for (int y = vy0; y < vy1; ++y) {
			int d = min(y - vy0, vy1 - 1 - y);
			unsigned int scale = 1024u;
			if (d < vfade)
				scale = smoothstep_q10((unsigned int)((d * 1024) / vfade));
			unsigned int alpha = (46u * scale + 512u) >> 10; /* 46 / 255 ~= 18% */
			if (alpha)
				blend_pixel(&kbd->pixels[(size_t)y * lw + (size_t)L.sep_x], sc,
					    alpha);
		}
	}

	/* 4. Resting glow (~8%) on Enter key + active press radial glow & luminous underlines */
	for (size_t i = 0; i < KBD_SLOT_COUNT; ++i) {
		const struct kbd_slot_def *s = &kbd_slots[i];
		struct kbd_rect r = slot_rect(&L, i, false);
		struct kbd_rgb kc = chord_at(c_left, c_mid, c_right,
					     (unsigned int)clamp_i(r.cx, 0, (int)lw - 1), lw);
		bool is_pressed = (kbd->pressed_key == (int)i);
		bool is_sticky = (s->action == ACT_SHIFT && kbd->shift_active) ||
				 (s->action == ACT_SYM && kbd->sym_active);

		if (s->action == ACT_ENTER && !is_pressed) {
			struct kbd_rgb ec = mix_rgb(c_mid, c_right, 165);
			draw_elliptical_glow(kbd->pixels, lw, kh, r.cx, r.cy, (r.w * 58) / 100,
					     (r.h * 58) / 100, ec, 20); /* ~8% resting glow */
		}

		if (is_pressed) {
			int rx = (s->zone == ZONE_COLLAPSE) ? max(22, r.w / 2) : (r.w * 65) / 100;
			int ry = (s->zone == ZONE_COLLAPSE) ? max(14, r.h / 2) : (r.h * 68) / 100;
			/* Soft elliptical radial glow (~28% chord color at center) */
			draw_elliptical_glow(kbd->pixels, lw, kh, r.cx, r.cy, rx, ry, kc, 72);

			if (s->zone != ZONE_COLLAPSE) {
				int uy = r.cy + (L.row_h * 27) / 100;
				int bar_w = clamp_i((r.w * 44) / 100, 14, L.row_h * 3);
				/* Crisp 2px feathered luminous underline (~82% chord color) */
				draw_underline_bar(kbd->pixels, lw, kh, r.cx, uy, bar_w, 2, kc,
						   209);
			}
		} else if (is_sticky) {
			int uy = r.cy + (L.row_h * 27) / 100;
			int bar_w = clamp_i((r.w * 42) / 100, 14, L.row_h * 2);
			/* Active sticky toggles keep a 1px luminous underline bar */
			draw_underline_bar(kbd->pixels, lw, kh, r.cx, uy, bar_w, 1, kc, 184);
		}
	}

	/* 5. Keycap labels and vector icons (zero button rectangles) */
	unsigned int icon_px = kbd->font_px ? kbd->font_px : clamp_u(kh / 15u, 16u, 36u);
	for (size_t i = 0; i < KBD_SLOT_COUNT; ++i) {
		const struct kbd_slot_def *s = &kbd_slots[i];
		struct kbd_rect r = slot_rect(&L, i, false);
		struct kbd_rgb kc = chord_at(c_left, c_mid, c_right,
					     (unsigned int)clamp_i(r.cx, 0, (int)lw - 1), lw);
		bool is_pressed = (kbd->pressed_key == (int)i);
		bool is_sticky = (s->action == ACT_SHIFT && kbd->shift_active) ||
				 (s->action == ACT_SYM && kbd->sym_active);

		struct kbd_rgb label_col;
		unsigned int opacity;
		int label_cy = (s->zone == ZONE_COLLAPSE) ? r.cy : (r.cy - 2);

		if (s->style == STYLE_ENTER) {
			struct kbd_rgb ec = mix_rgb(c_mid, c_right, 165);
			label_col = mix_rgb(ec, fg, 48);
			opacity = is_pressed ? 255u : 242u;
		} else if (s->style == STYLE_MODIFIER) {
			/* ~60% muted chord-tinted grey (brightened when pressed or sticky) */
			label_col = mix_rgb(fg, kc, is_sticky ? 128u : 76u);
			if (is_pressed)
				opacity = 240u;
			else if (is_sticky)
				opacity = 224u;
			else if (s->zone == ZONE_COLLAPSE)
				opacity = 120u;
			else
				opacity = 153u; /* 153 / 255 = 60% */
		} else {
			/* ~88% foreground color */
			label_col = is_pressed ? mix_rgb(fg, kc, 42u) : fg;
			opacity = is_pressed ? 255u : 224u; /* 224 / 255 = 88% */
		}

		if (s->action == ACT_SHIFT || s->action == ACT_BACKSPACE ||
		    s->action == ACT_ENTER || s->action == ACT_HIDE) {
			draw_icon_action(kbd->pixels, lw, kh, r.cx, label_cy, icon_px, s->action,
					 label_col, opacity);
		} else if (s->text_label) {
			draw_text_centered(kbd, kbd->pixels, lw, kh, r.cx, label_cy, s->text_label,
					   label_col, opacity);
		} else {
			char ch_str[2] = {slot_active_char(kbd, s), '\0'};
			if (ch_str[0])
				draw_text_centered(kbd, kbd->pixels, lw, kh, r.cx, label_cy,
						   ch_str, label_col, opacity);
		}
	}

	kbd->cache_valid = true;
	kbd->cache_lw = lw;
	kbd->cache_kh = kh;
	kbd->cache_bg[0] = bg.r;
	kbd->cache_bg[1] = bg.g;
	kbd->cache_bg[2] = bg.b;
	kbd->cache_fg[0] = fg.r;
	kbd->cache_fg[1] = fg.g;
	kbd->cache_fg[2] = fg.b;
	memcpy(kbd->cache_chord, chord_sig, sizeof(chord_sig));
	kbd->cache_pressed = kbd->pressed_key;
	kbd->cache_shift = kbd->shift_active;
	kbd->cache_sym = kbd->sym_active;

	*pixels_out = kbd->pixels;
	*kh_out = kh;
	return 0;
}

int kmscon_touch_kbd_blit(struct kmscon_touch_kbd *kbd, struct display *disp,
			  struct kmscon_text *txt, const struct tsm_screen_attr *attr)
{
	const uint32_t *pixels = NULL;
	unsigned int lw, lh, kh;
	int ret;

	if (!kbd || !kbd->visible || !disp || !txt || !attr)
		return 0;

	lw = kmscon_text_get_width(txt);
	lh = kmscon_text_get_height(txt);
	if (!lw || !lh)
		return 0;

	ret = kmscon_touch_kbd_render_buffer(kbd, lw, lh, attr, &pixels, &kh);
	if (ret)
		return ret;

	return display_blit_xrgb(disp, pixels, 0, lh - kh, lw, kh,
				 kmscon_text_get_orientation(txt));
}
