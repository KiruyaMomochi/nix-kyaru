"""Generate a live machine palette and per-VT kmscon configuration (stdlib only)."""
import argparse
import fcntl
import json
import math
import os
from pathlib import Path
import re
import shlex
import subprocess
import tempfile


def hex_color(value):
    if not re.fullmatch(r"#[0-9a-fA-F]{6}", value):
        raise argparse.ArgumentTypeError("expected #RRGGBB")
    return value.upper()


def to_lch(value):
    rgb = [int(value[i:i + 2], 16) / 255 for i in (1, 3, 5)]
    r, g, b = [v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4 for v in rgb]
    l = (0.4122214708*r + 0.5363325363*g + 0.0514459929*b) ** (1/3)
    m = (0.2119034982*r + 0.6806995451*g + 0.1073969566*b) ** (1/3)
    s = (0.0883024619*r + 0.2817188376*g + 0.6299787005*b) ** (1/3)
    L = 0.2104542553*l + 0.793617785*m - 0.0040720468*s
    a = 1.9779984951*l - 2.428592205*m + 0.4505937099*s
    b = 0.0259040371*l + 0.7827717662*m - 0.808675766*s
    return L, math.hypot(a, b), math.degrees(math.atan2(b, a)) % 360


def hue_mix(a, b, amount):
    return (a + ((b - a + 180) % 360 - 180) * amount) % 360


def mix(a, b, amount):
    return (a[0] + (b[0]-a[0])*amount, a[1] + (b[1]-a[1])*amount,
            hue_mix(a[2], b[2], amount))


def rgb(lch):
    L, C, h = lch
    # Reduce chroma, not RGB channels, when outside the sRGB gamut.
    channels = (0.0, 0.0, 0.0)
    for _ in range(80):
        a, b = C * math.cos(math.radians(h)), C * math.sin(math.radians(h))
        l = (L + 0.3963377774*a + 0.2158037573*b) ** 3
        m = (L - 0.1055613458*a - 0.0638541728*b) ** 3
        s = (L - 0.0894841775*a - 1.291485548*b) ** 3
        channels = (4.0767416621*l - 3.3077115913*m + 0.2309699292*s,
                    -1.2684380046*l + 2.6097574011*m - 0.3413193965*s,
                    -0.0041960863*l - 0.7034186147*m + 1.707614701*s)
        if all(-1e-6 <= v <= 1.000001 for v in channels):
            break
        C *= 0.95
    return [round(255 * (12.92*v if v <= 0.0031308 else 1.055*max(0, v)**(1/2.4)-0.055))
            for v in channels]


def hex_rgb(channels):
    return '#' + ''.join(f'{v:02X}' for v in channels)


def palette(primary, accent):
    p, a = to_lch(primary), to_lch(accent)
    # A deeper rotation keeps warm seeds plum rather than red-brown. sRGB
    # (24, 16, 20) is OKLCH L~0.185; L=0.135 would be almost black (~14, 7, 10).
    shadow = hue_mix(p[2], 305, 0.50)
    colors = {
        'background': rgb((0.185, 0.016, shadow)),
        'foreground': rgb((0.89, 0.025, p[2])),
        'black': rgb((0.23, 0.020, shadow)),
        'light-grey': rgb((0.80, 0.025, p[2])),
        'dark-grey': rgb((0.44, 0.026, shadow)),
        'white': rgb((0.95, 0.012, p[2])),
    }
    for name, hue in [('red', 20), ('green', 145), ('yellow', 80),
                      ('blue', 265), ('magenta', 330), ('cyan', 205)]:
        h = hue_mix(hue, p[2], 0.12)
        colors[name] = rgb((0.70, 0.105, h))
        colors['light-' + name] = rgb((0.82, 0.085, h))
    rooms = {}
    center_h = hue_mix(a[2], p[2], 0.5)
    # Direction follows accent -> primary so warm machines warm up across VTs and cool machines deepen.
    step_sign = 1.0 if ((p[2] - a[2] + 540) % 360 - 180) >= 0 else -1.0
    room_c = max(0.112, min(0.145, max(p[1], a[1]) * 1.15))
    for n in range(1, 13):
        slot = 0 if n == 1 else (n - 2) % 5
        cycle = 0 if n < 7 else 1
        # 5 distinct rooms (~24 deg hue step each across a 96 deg arc around the machine's chord)
        offset = (-48.0 + 24.0 * slot + 10.0 * cycle) * step_sign
        h = (center_h + offset) % 360
        bg_h = hue_mix(h, 305.0, 0.42)
        bg = rgb((0.185, 0.019, bg_h))
        rooms[f'tty{n}'] = {
            'vtIndex': n, 'bg': bg, 'fg': colors['foreground'],
            'c_left': rgb((0.77, room_c, (h - 22) % 360)),
            'c_mid': rgb((0.79, room_c * 0.96, h)),
            'c_right': rgb((0.76, room_c, (h + 24) % 360)),
            'vt_col': rgb((0.75, room_c * 0.92, h)),
            'dim_col': rgb((0.50, room_c * 0.55, h)),
            'login_col': rgb((0.78, room_c * 0.45, h)),
        }
    return colors, rooms


def atomic_text(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix='.' + path.name, dir=path.parent)
    try:
        with os.fdopen(fd, 'w') as out:
            out.write(text)
            os.fchmod(out.fileno(), 0o644)
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


def apply(args):
    root = args.output
    root.mkdir(parents=True, exist_ok=True)
    with (root / '.lock').open('w') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        seed = json.loads(args.seed.read_text())
        override_path = root / 'override.json'
        override = {} if args.reset or not override_path.exists() else json.loads(override_path.read_text())
        for key in ('primary', 'accent', 'mood'):
            if getattr(args, key) is not None:
                override[key] = getattr(args, key)
        if args.harmonize:
            override['primary'] = hex_rgb(rgb(mix(to_lch(args.harmonize), to_lch(seed['primary']), 0.35)))
        current = seed | override
        for key in ('primary', 'accent'):
            hex_color(current[key])
        colors, rooms = palette(current['primary'], current['accent'])
        current.update(palette=colors, rooms=rooms)
        current.setdefault('mood', 'auto')
        kmscon = root / 'kmscon'
        for tty in rooms:
            (kmscon / tty).mkdir(parents=True, exist_ok=True)
        atomic_text(root / 'current.json', json.dumps(current, indent=2) + '\n')
        generator = args.generator if args.generator is not None else seed.get('kmsconExtraGenerator')
        if generator:
            subprocess.run(shlex.split(generator) + [str(root / 'current.json'), str(kmscon)], check=True)
        template_path = args.template or Path(seed['kmsconTemplate'])
        template = template_path.read_text()
        # Generated values replace only theme keys; preserve all base font, IME and XKB settings.
        base = '\n'.join(line for line in template.splitlines()
                         if not re.match(r'^(palette(?:-[\w-]+)?|padding|issue|issue-path|asciicast|asciicast-loop)(?:=|$)', line))
        for tty, room in rooms.items():
            directory = kmscon / tty
            vt_palette = colors | {'background': room['bg']}
            lines = [base, f"padding={current['kmsconPadding']}", 'palette=custom']
            lines += [f"palette-{key}=" + ', '.join(map(str, value)) for key, value in vt_palette.items()]
            if (directory / 'issue').exists():
                lines += ['issue', f'issue-path={directory}/issue']
            if (directory / 'cast').exists():
                lines += [f'asciicast={directory}/cast', 'asciicast-loop']
            atomic_text(directory / 'kmscon.conf', '\n'.join(lines) + '\n')
        if override:
            atomic_text(override_path, json.dumps(override, indent=2) + '\n')
        elif override_path.exists():
            override_path.unlink()
    if root == Path('/run/machine-theme') and not args.no_reload:
        reload_idle_vts(rooms)


def reload_idle_vts(rooms):
    try:
        active = Path('/sys/class/tty/tty0/active').read_text().strip()
    except OSError:
        active = ''
    to_restart = []
    for tty in rooms:
        if tty == active:
            continue
        unit = f'kmsconvt@{tty}.service'
        res = subprocess.run(['systemctl', 'show', '-p', 'MainPID', '--value', unit],
                             capture_output=True, text=True)
        pid = res.stdout.strip()
        if not pid or pid == '0':
            continue
        try:
            kmscon_kids = Path(f'/proc/{pid}/task/{pid}/children').read_text().split()
            busy = any(Path(f'/proc/{k}/task/{k}/children').read_text().strip() for k in kmscon_kids)
        except OSError:
            continue
        if not busy:
            to_restart.append(unit)
    if to_restart:
        subprocess.run(['systemctl', 'try-restart', '--no-block', *to_restart], check=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ('primary', 'accent', 'harmonize'):
        parser.add_argument('--' + key, type=hex_color)
    parser.add_argument('--mood', choices=['auto', 'calm', 'peek', 'smile', 'sleepy'])
    parser.add_argument('--reset', action='store_true')
    parser.add_argument('--no-reload', action='store_true')
    parser.add_argument('--seed', type=Path, default=Path('/etc/machine-theme.json'))
    parser.add_argument('--output', type=Path, default=Path('/run/machine-theme'))
    parser.add_argument('--template', type=Path)
    parser.add_argument('--generator')
    args = parser.parse_args()
    try:
        apply(args)
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        parser.exit(1, f'machine-theme-apply: {exc}\n')


if __name__ == '__main__':
    main()
