/*
 * kmscon - Native Pixel-Level Frameless Starlight Touch Keyboard
 *
 * SPDX-License-Identifier: MIT
 */

#ifndef KMSCON_TOUCH_KBD_H
#define KMSCON_TOUCH_KBD_H

#include <libtsm.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "config.h"
#include "font/font.h"
#include "input/input.h"
#include "render/text.h"
#include "video/video.h"

struct kmscon_touch_kbd;

enum kmscon_touch_key_kind {
	KMSCON_TOUCH_KEY_CHAR = 0,
	KMSCON_TOUCH_KEY_BACKSPACE,
	KMSCON_TOUCH_KEY_TAB,
	KMSCON_TOUCH_KEY_ENTER,
};

typedef void (*kmscon_touch_kbd_key_cb)(enum kmscon_touch_key_kind kind, uint32_t ch, void *data);
typedef void (*kmscon_touch_kbd_redraw_cb)(void *data);

int kmscon_touch_kbd_new(struct kmscon_touch_kbd **out, const struct kmscon_conf_t *conf,
			 kmscon_touch_kbd_key_cb key_cb, kmscon_touch_kbd_redraw_cb redraw_cb,
			 void *data);
void kmscon_touch_kbd_free(struct kmscon_touch_kbd *kbd);
void kmscon_touch_kbd_reset(struct kmscon_touch_kbd *kbd);

bool kmscon_touch_kbd_is_visible(const struct kmscon_touch_kbd *kbd);
void kmscon_touch_kbd_set_visible(struct kmscon_touch_kbd *kbd, bool visible);
void kmscon_touch_kbd_toggle(struct kmscon_touch_kbd *kbd);

void kmscon_touch_kbd_set_chord(struct kmscon_touch_kbd *kbd, const uint8_t c_left[3],
				const uint8_t c_mid[3], const uint8_t c_right[3]);

unsigned int kmscon_touch_kbd_height(unsigned int logical_height);

bool kmscon_touch_kbd_pointer_event(struct kmscon_touch_kbd *kbd,
				    const struct input_pointer_event *ev, unsigned int lw,
				    unsigned int lh);

int kmscon_touch_kbd_render_buffer(struct kmscon_touch_kbd *kbd, unsigned int lw, unsigned int lh,
				   const struct tsm_screen_attr *attr, const uint32_t **pixels_out,
				   unsigned int *kh_out);

int kmscon_touch_kbd_blit(struct kmscon_touch_kbd *kbd, struct display *disp,
			  struct kmscon_text *txt, const struct tsm_screen_attr *attr);

#endif /* KMSCON_TOUCH_KBD_H */
