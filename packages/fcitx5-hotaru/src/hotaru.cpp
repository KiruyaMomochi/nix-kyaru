// fcitx5 addon: an on-screen keyboard that lives inside fcitx.
//
// KWin keeps fcitx5 as its one input method and shows input-panel surfaces
// from it, on the desktop and on the lock screen alike. This addon opens one
// on fcitx's own connection to KWin and lets KWin decide when it is seen.
//
// It is also fcitx's on-screen keyboard user interface: once a finger
// touches it, fcitx switches to on-screen keyboard mode, classicui steps
// aside, and candidates come here to be drawn in the strip above the keys.
// A key on a physical keyboard switches back.

#include <fcntl.h>
#include <linux/input.h>
#include <linux/uinput.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <cctype>
#include <cerrno>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <functional>
#include <map>
#include <memory>
#include <set>
#include <tuple>
#include <vector>
#include <cairo.h>
#include <wayland-client.h>
#include <dbus_public.h>
#include <wayland_public.h>
#include <fcitx-utils/dbus/bus.h>
#include <fcitx-utils/dbus/matchrule.h>
#include <fcitx-utils/dbus/variant.h>
#include <fcitx-utils/event.h>
#include <fcitx-utils/log.h>
#include <fcitx/action.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addoninstance.h>
#include <fcitx/addonmanager.h>
#include <fcitx/candidatelist.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputmethodentry.h>
#include <fcitx/inputmethodengine.h>
#include <fcitx/inputmethodmanager.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/menu.h>
#include <fcitx/statusarea.h>
#include <fcitx/userinterface.h>
#include <fcitx/userinterfacemanager.h>
#include "input-method-unstable-v1-client.h"
#include "keyboard.h"
#include "theme.h"
#include "xdg-output-unstable-v1-client.h"
// From fcitx5's source; see CMakeLists.txt.
#include "wl_surface.h"

namespace hotaru {

FCITX_DEFINE_LOG_CATEGORY(log, "hotaru");
#define HOTARU_DEBUG() FCITX_LOGC(::hotaru::log, Debug)
#define HOTARU_WARN() FCITX_LOGC(::hotaru::log, Warn)

class Addon;

// One shm buffer, freed when the compositor releases it.
struct Buffer {
    wl_buffer *buffer = nullptr;
    void *data = nullptr;
    size_t size = 0;
    int width = 0, height = 0;
    bool busy = false;    // the compositor is holding it
    bool retired = false; // to be freed as soon as it's let go

    static Buffer *create(wl_shm *shm, int width, int height) {
        const int stride = width * 4;
        const size_t size = size_t(stride) * height;
        int fd = memfd_create("hotaru", MFD_CLOEXEC);
        if (fd < 0 || ftruncate(fd, size) < 0) {
            if (fd >= 0) {
                close(fd);
            }
            return nullptr;
        }
        void *data = mmap(nullptr, size, PROT_READ | PROT_WRITE, MAP_SHARED,
                          fd, 0);
        if (data == MAP_FAILED) {
            close(fd);
            return nullptr;
        }
        auto *pool = wl_shm_create_pool(shm, fd, size);
        auto *self = new Buffer;
        self->buffer = wl_shm_pool_create_buffer(pool, 0, width, height,
                                                 stride,
                                                 WL_SHM_FORMAT_ARGB8888);
        self->data = data;
        self->size = size;
        self->width = width;
        self->height = height;
        wl_shm_pool_destroy(pool);
        close(fd);
        static const wl_buffer_listener listener = {
            .release =
                [](void *data, wl_buffer *) {
                    auto *self = static_cast<Buffer *>(data);
                    self->busy = false;
                    if (self->retired) {
                        delete self;
                    }
                },
        };
        wl_buffer_add_listener(self->buffer, &listener, self);
        return self;
    }

    ~Buffer() {
        wl_buffer_destroy(buffer);
        munmap(data, size);
    }
};

// Recently used emoji and kaomoji, one per line, kept across restarts.
std::string recentPath(const char *name) {
    const char *data = std::getenv("XDG_DATA_HOME");
    const char *home = std::getenv("HOME");
    std::string dir = data && *data ? data
                                    : std::string(home ? home : "") +
                                          "/.local/share";
    return dir + "/fcitx5/hotaru/" + name;
}

std::vector<std::string> loadRecent(const char *name) {
    std::vector<std::string> items;
    std::ifstream in(recentPath(name));
    for (std::string line; std::getline(in, line);) {
        if (!line.empty()) {
            items.push_back(line);
        }
    }
    return items;
}

void saveRecent(const std::vector<std::string> &emoji,
                const std::vector<std::string> &kaomoji) {
    std::filesystem::create_directories(
        std::filesystem::path(recentPath("x")).parent_path());
    for (auto [name, items] :
         {std::pair{"recent-emoji", &emoji},
          std::pair{"recent-kaomoji", &kaomoji}}) {
        std::ofstream out(recentPath(name));
        for (const auto &item : *items) {
            out << item << '\n';
        }
    }
}

// How far from each key's centre presses land, for moving the keys' hit areas
// to where the thumbs really go. Running totals per key and nothing else: a
// log in order would be everything that was typed.
class TouchStats {
public:
    TouchStats() {
        load("touches.tsv", sums_);
        load("corrections.tsv", fixes_);
    }
    ~TouchStats() { save(); }

    void add(const std::string &page, const char *rotation,
             const std::string &key, double dx, double dy) {
        count(sums_[{page, rotation, key}], dx, dy);
    }

    // A press on `from` taken back and retyped as its neighbour `to`: where
    // that press landed on `from`.
    void addCorrection(const std::string &page, const char *rotation,
                       const std::string &from, const std::string &to,
                       double dx, double dy) {
        count(fixes_[{page, rotation, from + ">" + to}], dx, dy);
    }

private:
    struct Sum {
        long n = 0;
        double x = 0, y = 0, xx = 0, yy = 0;
    };
    using Sums = std::map<std::tuple<std::string, std::string, std::string>, Sum>;

    static void load(const char *name, Sums &sums) {
        std::ifstream in(recentPath(name));
        std::string page, rotation, key;
        Sum s;
        while (in >> page >> rotation >> key >> s.n >> s.x >> s.y >> s.xx >>
               s.yy) {
            sums[{page, rotation, key}] = s;
        }
    }

    static void write(const char *name, const Sums &sums) {
        const std::filesystem::path path = recentPath(name);
        std::error_code ec;
        std::filesystem::create_directories(path.parent_path(), ec);
        auto temp = path;
        temp += ".new";
        {
            std::ofstream out(temp);
            out.precision(12);
            for (const auto &[where, s] : sums) {
                const auto &[page, rotation, key] = where;
                out << page << '\t' << rotation << '\t' << key << '\t' << s.n
                    << '\t' << s.x << '\t' << s.y << '\t' << s.xx << '\t'
                    << s.yy << '\n';
            }
        }
        std::filesystem::rename(temp, path, ec);
    }

    void count(Sum &s, double dx, double dy) {
        s.n++;
        s.x += dx;
        s.y += dy;
        s.xx += dx * dx;
        s.yy += dy * dy;
        if (++unsaved_ >= 20) {
            save();
        }
    }

    void save() {
        if (!unsaved_) {
            return;
        }
        unsaved_ = 0;
        write("touches.tsv", sums_);
        write("corrections.tsv", fixes_);
    }

    Sums sums_, fixes_;
    int unsaved_ = 0;
};

// Virtual keyboard device for modifier chords (Ctrl+C, Ctrl+Z, Alt+., etc.).
// KWin drops modifiers on zwp_input_method_context_v1.keysym for text-input-v3
// clients; opened at startup so libinput already sees the device on first tap.
class Uinput {
public:
    Uinput() {
        fd_ = open("/dev/uinput", O_WRONLY | O_NONBLOCK | O_CLOEXEC);
        if (fd_ < 0) {
            return;
        }
        ioctl(fd_, UI_SET_EVBIT, EV_KEY);
        for (int k = KEY_ESC; k <= KEY_MICMUTE; k++) {
            ioctl(fd_, UI_SET_KEYBIT, k);
        }
        uinput_setup usetup{};
        usetup.id.bustype = BUS_VIRTUAL;
        usetup.id.vendor = 0x1209;
        usetup.id.product = 0x4854;
        std::snprintf(usetup.name, UINPUT_MAX_NAME_SIZE, "hotaru-keys");
        if (ioctl(fd_, UI_DEV_SETUP, &usetup) < 0 ||
            ioctl(fd_, UI_DEV_CREATE) < 0) {
            close(fd_);
            fd_ = -1;
        }
    }

    ~Uinput() {
        if (fd_ >= 0) {
            ioctl(fd_, UI_DEV_DESTROY);
            close(fd_);
        }
    }

    static uint16_t evdevOf(uint32_t sym, bool *needShift) {
        if (needShift) {
            *needShift = false;
        }
        if (sym >= 'A' && sym <= 'Z') {
            if (needShift) {
                *needShift = true;
            }
            sym = std::tolower(sym);
        }
        switch (sym) {
        case 'a': return KEY_A; case 'b': return KEY_B; case 'c': return KEY_C;
        case 'd': return KEY_D; case 'e': return KEY_E; case 'f': return KEY_F;
        case 'g': return KEY_G; case 'h': return KEY_H; case 'i': return KEY_I;
        case 'j': return KEY_J; case 'k': return KEY_K; case 'l': return KEY_L;
        case 'm': return KEY_M; case 'n': return KEY_N; case 'o': return KEY_O;
        case 'p': return KEY_P; case 'q': return KEY_Q; case 'r': return KEY_R;
        case 's': return KEY_S; case 't': return KEY_T; case 'u': return KEY_U;
        case 'v': return KEY_V; case 'w': return KEY_W; case 'x': return KEY_X;
        case 'y': return KEY_Y; case 'z': return KEY_Z;
        case '1': return KEY_1; case '2': return KEY_2; case '3': return KEY_3;
        case '4': return KEY_4; case '5': return KEY_5; case '6': return KEY_6;
        case '7': return KEY_7; case '8': return KEY_8; case '9': return KEY_9;
        case '0': return KEY_0;
        case '-': return KEY_MINUS; case '=': return KEY_EQUAL;
        case '[': return KEY_LEFTBRACE; case ']': return KEY_RIGHTBRACE;
        case '\\': return KEY_BACKSLASH; case ';': return KEY_SEMICOLON;
        case '\'': return KEY_APOSTROPHE; case '`': return KEY_GRAVE;
        case ',': return KEY_COMMA; case '.': return KEY_DOT;
        case '/': return KEY_SLASH; case ' ': return KEY_SPACE;
        case '|':
            if (needShift) *needShift = true;
            return KEY_BACKSLASH;
        case '_':
            if (needShift) *needShift = true;
            return KEY_MINUS;
        case 0xff08: return KEY_BACKSPACE;
        case 0xff09: return KEY_TAB;
        case 0xff0d: return KEY_ENTER;
        case 0xff1b: return KEY_ESC;
        case 0xff51: return KEY_LEFT;
        case 0xff52: return KEY_UP;
        case 0xff53: return KEY_RIGHT;
        case 0xff54: return KEY_DOWN;
        case 0xffff: return KEY_DELETE;
        default: return 0;
        }
    }

    bool send(uint32_t sym, uint32_t mods) {
        if (fd_ < 0) {
            return false;
        }
        bool symShift = false;
        const uint16_t code = evdevOf(sym, &symShift);
        if (!code) {
            return false;
        }
        const bool sh = symShift || (mods & Keyboard::ModShift);
        const bool ct = (mods & Keyboard::ModCtrl) != 0;
        const bool al = (mods & Keyboard::ModAlt) != 0;
        if (ct) emit(EV_KEY, KEY_LEFTCTRL, 1);
        if (al) emit(EV_KEY, KEY_LEFTALT, 1);
        if (sh) emit(EV_KEY, KEY_LEFTSHIFT, 1);
        emit(EV_SYN, SYN_REPORT, 0);
        emit(EV_KEY, code, 1);
        emit(EV_SYN, SYN_REPORT, 0);
        emit(EV_KEY, code, 0);
        emit(EV_SYN, SYN_REPORT, 0);
        if (sh) emit(EV_KEY, KEY_LEFTSHIFT, 0);
        if (al) emit(EV_KEY, KEY_LEFTALT, 0);
        if (ct) emit(EV_KEY, KEY_LEFTCTRL, 0);
        emit(EV_SYN, SYN_REPORT, 0);
        return true;
    }

private:
    void emit(uint16_t type, uint16_t code, int32_t value) {
        input_event ev{};
        ev.type = type;
        ev.code = code;
        ev.value = value;
        [[maybe_unused]] auto r = ::write(fd_, &ev, sizeof(ev));
    }

    int fd_ = -1;
};

// Watches the direct touchscreen (only while the keyboard is hidden on a
// focused field) to tell a tap apart from a scroll or a window-resize echo.
// KWin emits adoptInputMethodContext -> surrounding_text on every text-input-v3
// v1 commit while enabled, so protocol events alone cannot tell them apart.
class TouchTap {
public:
    void setWakeCallback(std::function<void()> cb) { onWake_ = std::move(cb); }

    void setWatching(fcitx::EventLoop &loop, bool watch) {
        if (watch == watching_) {
            return;
        }
        watching_ = watch;
        resetGesture();
        if (!watch) {
            if (io_) {
                io_->setEnabled(false);
            }
            return;
        }
        if (fd_ < 0) {
            openDevice(loop);
        }
        if (fd_ >= 0) {
            drain();
            io_->setEnabled(true);
        }
    }

    void resetGesture() {
        down_ = false;
        hasX_ = hasY_ = false;
        slid_ = false;
        multiSlot_ = false;
        pendingWake_ = false;
        lastTapAt_ = 0;
    }

    bool shouldWake(uint64_t hiddenAt) {
        const uint64_t t = fcitx::now(CLOCK_MONOTONIC);
        if (fd_ < 0) {
            // No accessible touchscreen node: ignore the immediate resize echo
            // from unmapping our own panel, allow later updates through.
            return t - hiddenAt > 250000;
        }
        if (lastTapAt_ > 0 && t - lastTapAt_ < 200000) {
            lastTapAt_ = 0;
            return true;
        }
        if (down_ && !slid_ && !multiSlot_) {
            pendingWake_ = true;
        }
        return false;
    }

    ~TouchTap() { closeDevice(); }

private:
    static bool testBit(const unsigned long *bits, int bit) {
        constexpr int BpL = sizeof(unsigned long) * 8;
        return (bits[bit / BpL] & (1UL << (bit % BpL))) != 0;
    }

    void openDevice(fcitx::EventLoop &loop) {
        std::error_code ec;
        for (const auto &entry :
             std::filesystem::directory_iterator("/dev/input", ec)) {
            const auto name = entry.path().filename().string();
            if (name.rfind("event", 0) != 0) {
                continue;
            }
            int fd = ::open(entry.path().c_str(),
                            O_RDONLY | O_NONBLOCK | O_CLOEXEC);
            if (fd < 0) {
                continue;
            }
            unsigned long props[(INPUT_PROP_CNT + sizeof(long) * 8 - 1) /
                                (sizeof(long) * 8)]{};
            unsigned long evbits[(EV_MAX + sizeof(long) * 8) /
                                 (sizeof(long) * 8)]{};
            unsigned long absbits[(ABS_MAX + sizeof(long) * 8) /
                                  (sizeof(long) * 8)]{};
            if (ioctl(fd, EVIOCGPROP(sizeof(props)), props) < 0 ||
                !testBit(props, INPUT_PROP_DIRECT) ||
                ioctl(fd, EVIOCGBIT(0, sizeof(evbits)), evbits) < 0 ||
                !testBit(evbits, EV_ABS) ||
                ioctl(fd, EVIOCGBIT(EV_ABS, sizeof(absbits)), absbits) < 0 ||
                (!testBit(absbits, ABS_MT_POSITION_X) &&
                 !testBit(absbits, ABS_X))) {
                ::close(fd);
                continue;
            }
            input_absinfo ax{}, ay{};
            const int codeX =
                testBit(absbits, ABS_MT_POSITION_X) ? ABS_MT_POSITION_X : ABS_X;
            const int codeY =
                testBit(absbits, ABS_MT_POSITION_Y) ? ABS_MT_POSITION_Y : ABS_Y;
            ioctl(fd, EVIOCGABS(codeX), &ax);
            ioctl(fd, EVIOCGABS(codeY), &ay);
            // ~4 mm of travel separates a tap from scrolling a page.
            slopX_ = ax.resolution > 0
                         ? ax.resolution * 4
                         : std::max(1, (ax.maximum - ax.minimum) / 60);
            slopY_ = ay.resolution > 0
                         ? ay.resolution * 4
                         : std::max(1, (ay.maximum - ay.minimum) / 60);
            fd_ = fd;
            io_ = loop.addIOEvent(
                fd_, fcitx::IOEventFlag::In,
                [this](fcitx::EventSourceIO *, int, fcitx::IOEventFlags flags) {
                    if (flags.test(fcitx::IOEventFlag::Err) ||
                        flags.test(fcitx::IOEventFlag::Hup)) {
                        closeDevice();
                        return true;
                    }
                    readEvents();
                    return true;
                });
            io_->setEnabled(false);
            FCITX_LOGC(::hotaru::log, Info)
                << "touchscreen " << entry.path().string() << " slop " << slopX_
                << "x" << slopY_;
            return;
        }
    }

    void closeDevice() {
        io_.reset();
        if (fd_ >= 0) {
            ::close(fd_);
            fd_ = -1;
        }
    }

    void drain() {
        input_event ev[32];
        while (::read(fd_, ev, sizeof(ev)) > 0) {
        }
    }

    void readEvents() {
        input_event ev[32];
        for (;;) {
            const ssize_t n = ::read(fd_, ev, sizeof(ev));
            if (n < 0) {
                if (errno == ENODEV) {
                    closeDevice();
                }
                return;
            }
            if (n == 0) {
                return;
            }
            const size_t count = size_t(n) / sizeof(input_event);
            for (size_t i = 0; i < count; i++) {
                step(ev[i]);
            }
        }
    }

    void step(const input_event &ev) {
        if (ev.type == EV_KEY && ev.code == BTN_TOUCH) {
            if (ev.value == 1) {
                down_ = true;
                downAt_ = fcitx::now(CLOCK_MONOTONIC);
                hasX_ = hasY_ = false;
                slid_ = false;
                multiSlot_ = false;
                pendingWake_ = false;
            } else if (ev.value == 0) {
                const uint64_t t = fcitx::now(CLOCK_MONOTONIC);
                const bool cleanTap =
                    down_ && !slid_ && !multiSlot_ && (t - downAt_ < 300000);
                down_ = false;
                if (cleanTap) {
                    if (pendingWake_) {
                        pendingWake_ = false;
                        if (onWake_) {
                            onWake_();
                        }
                    } else {
                        lastTapAt_ = t;
                    }
                } else {
                    pendingWake_ = false;
                    lastTapAt_ = 0;
                }
            }
        } else if (ev.type == EV_ABS && down_) {
            if (ev.code == ABS_MT_SLOT && ev.value != 0) {
                multiSlot_ = true;
                slid_ = true;
                pendingWake_ = false;
            } else if (!multiSlot_ &&
                       (ev.code == ABS_MT_POSITION_X || ev.code == ABS_X)) {
                if (!hasX_) {
                    x0_ = ev.value;
                    hasX_ = true;
                } else if (std::abs(ev.value - x0_) > slopX_) {
                    slid_ = true;
                    pendingWake_ = false;
                }
            } else if (!multiSlot_ &&
                       (ev.code == ABS_MT_POSITION_Y || ev.code == ABS_Y)) {
                if (!hasY_) {
                    y0_ = ev.value;
                    hasY_ = true;
                } else if (std::abs(ev.value - y0_) > slopY_) {
                    slid_ = true;
                    pendingWake_ = false;
                }
            }
        }
    }

    int fd_ = -1;
    int32_t slopX_ = 20, slopY_ = 20;
    int32_t x0_ = 0, y0_ = 0;
    bool watching_ = false;
    bool down_ = false;
    bool hasX_ = false, hasY_ = false;
    bool slid_ = false;
    bool multiSlot_ = false;
    bool pendingWake_ = false;
    uint64_t downAt_ = 0, lastTapAt_ = 0;
    std::unique_ptr<fcitx::EventSourceIO> io_;
    std::function<void()> onWake_;
};

// What the keyboard shows besides its keys, gathered from fcitx.
struct State {
    Candidates candidates;
    bool chinese = false;
    std::vector<std::string> imLabels;
    int imCurrent = -1;
    bool pad = false;
    bool hints = false;
    bool zhuyin = false;
    bool kana = false;
    bool terminal = false;
    std::vector<MenuEntry> menu;
};

// fcitx's connection to KWin. Only the input method's own connection gets
// zwp_input_panel_v1, so connections without it are left alone.
class Connection {
public:
    Connection(Addon *addon, wl_display *display);
    ~Connection();

    bool hasPanel() const { return panel_ != nullptr; }
    bool shown() const { return surface_ != nullptr; }
    bool waitingForTap() const { return focused_ && userHidden_ && allowed_; }
    // Some text field has focus. Without one KWin won't show the panel, and
    // a buffer committed then is left on screen, drawn but dead to touch.
    void setFocused(bool focused);
    void setAllowed(bool allowed, bool quietIfFocused);
    // The hide key: unmap until a text field is touched again.
    void userHide();
    void userShow();
    void setState(const State &state);
    void openPickerPage(int page);

private:
    void globalRemove(uint32_t name);
    void global(wl_registry *registry, uint32_t name, const char *interface,
                uint32_t version);
    void seatCapabilities(uint32_t caps);
    void show();
    void hide();
    void draw();
    void press(int32_t id, double x, double y);
    void move(int32_t id, double x, double y);
    void lift(int32_t id);
    void cancel();
    void startRepeat(int32_t id, uint32_t sym);
    void startLongPress(int32_t id);
    void longPress(int32_t id);
    void perform(const Keyboard::Action &action);

    Addon *addon_;
    wl_display *display_;
    wl_registry *registry_ = nullptr;
    wl_compositor *compositor_ = nullptr;
    wl_shm *shm_ = nullptr;
    wl_seat *seat_ = nullptr;
    wl_touch *touch_ = nullptr;
    wl_pointer *pointer_ = nullptr;
    wl_output *output_ = nullptr;
    zxdg_output_manager_v1 *xdgOutputManager_ = nullptr;
    zxdg_output_v1 *xdgOutput_ = nullptr;
    zwp_input_panel_v1 *panel_ = nullptr;

    // Every surface on fcitx's connection must carry fcitx's WlSurface
    // wrapper: classicui reads it off any surface a touch or pointer event
    // names, and skips those whose userData() is empty.
    std::unique_ptr<fcitx::wayland::WlSurface> surface_;
    wl_surface *rawSurface() {
        return surface_ ? static_cast<wl_surface *>(*surface_) : nullptr;
    }
    zwp_input_panel_surface_v1 *panelSurface_ = nullptr;

    int32_t scale_ = 1;
    uint32_t outputName_ = 0;
    int32_t logicalWidth_ = 0, logicalHeight_ = 0;
    int32_t transform_ = WL_OUTPUT_TRANSFORM_NORMAL;
    int32_t width_ = 0, height_ = 0;
    bool userHidden_ = false;
    bool focused_ = false;
    bool allowed_ = true;

    // Every finger on the keyboard, by touch id; the mouse is one more.
    struct Finger {
        int key = -1;
        double x = 0, startX = 0;
        bool done = false;  // already typed: a later finger rolled over it
        bool popup = false; // holding opened the alternates
    };
    std::map<int32_t, Finger> fingers_;
    static constexpr int32_t Mouse = -100;
    double pointerX_ = 0, pointerY_ = 0;
    bool pointerDown_ = false;

    Keyboard keyboard_;
    Theme theme_;
    TouchStats touches_;
    void countPress(int32_t id, int key, double x, double y);
    void countErase();
    void forgetPresses();
    // The keys behind the current composition, only in memory and only until
    // it ends, to tell which of them got erased and typed differently.
    struct Pressed {
        int key = -1;
        Keyboard::Landing at;
    };
    std::vector<Pressed> pressed_, erased_;
    Pressed miss_, missedTo_;
    int differing_ = 0;
    bool retyping_ = false;
    uint64_t erasedAt_ = 0;
    bool privateField_ = false; // passwords and the like: nothing is counted
    // Backspace repeating and the long press timer, and whose they are.
    std::unique_ptr<fcitx::EventSourceTime> repeat_, longPress_;
    void drawFrame();
    Buffer *acquireBuffer(int width, int height);
    void retireBuffers();
    std::unique_ptr<fcitx::EventSource> frame_;
    std::vector<Buffer *> buffers_;
    int32_t repeatFinger_ = 0, longPressFinger_ = 0;
};

class Addon : public fcitx::VirtualKeyboardUserInterface {
public:
    explicit Addon(fcitx::Instance *instance);
    ~Addon() override;

    fcitx::Instance *instance() { return instance_; }

    // UserInterface. Only used in on-screen keyboard mode; classicui has the
    // physical keyboard.
    void update(fcitx::UserInterfaceComponent component,
                fcitx::InputContext *ic) override;
    bool available() override;
    void suspend() override {}
    void resume() override { refresh(); }
    bool isVirtualKeyboardVisible() const override;
    // KWin decides when the panel is seen; these only undo the hide key.
    void showVirtualKeyboard() override;
    void hideVirtualKeyboard() override {}

    // Called by a connection: a finger is on the keyboard.
    void touched();
    void type(uint32_t sym);
    void chord(uint32_t sym, uint32_t mods);
    void selectCandidate(int index);
    // Put text in as is, past the input method: what's being spelled is
    // settled first, the way punctuation would.
    void commitText(const std::string &text);
    // A line break in the field rather than Enter, which chat apps take as
    // send.
    void newline();
    void toggleLanguage();
    // One from the current group's list, as the language key's row shows it.
    void switchInputMethod(int index);
    void activateMenuItem(int index);
    void refresh();
    bool panelAllowed() const {
        return greeter_ || screenLocked_ || lockScreenField_ || tabletMode_ ||
               !kwinManaged_;
    }
    void syncTapWatch();
    void noteUserHide();

private:
    FCITX_ADDON_DEPENDENCY_LOADER(wayland, instance_->addonManager());
    FCITX_ADDON_DEPENDENCY_LOADER(dbus, instance_->addonManager());

    void initSessionWatch();
    void queryTabletMode();
    void queryScreenLocked();
    void setTabletMode(bool on);
    void setScreenLocked(bool locked);
    void updateAllowed(bool quietIfFocused);
    void setFocused(bool focused);
    // The switches fcitx would list under Ctrl+~ / the tray icon.
    std::vector<fcitx::Action *> menuActions(fcitx::InputContext *ic);
    // rime's schemas, from its menu in the status area: name and action.
    // Only there while rime is the input method.
    std::vector<std::pair<std::string, fcitx::Action *>>
    rimeSchemas(fcitx::InputContext *ic);

    fcitx::Instance *instance_;
    Uinput uinput_;
    TouchTap tap_;
    uint64_t uinputUntil_ = 0;
    uint64_t hiddenAt_ = 0;
    bool greeter_ = false;
    bool kwinManaged_ = false;
    bool tabletMode_ = false;
    bool screenLocked_ = false;
    bool lockScreenField_ = false;
    std::unique_ptr<fcitx::dbus::Slot> queryTabletSlot_, queryLockSlot_;
    std::vector<std::unique_ptr<fcitx::dbus::Slot>> dbusSlots_;
    State state_;
    bool hints_ = false;
    int termOverride_ = -1; // -1: auto by focused program, 0: off, 1: on
    std::string lastProgram_;
    enum class ExtraItem { Hints, Terminal, Emoji, Kaomoji };
    std::vector<ExtraItem> extraMenu_;
    // What each label in the language key's row switches to: an input
    // method, and for rime which schema. rime's schema names are kept from
    // the last time it was on, so they still show while on EN.
    struct Choice {
        std::string im, schema;
    };
    std::vector<Choice> choices_;
    std::vector<std::string> rimeSchemaNames_;
    // Candidate list the strip's words came from, and how to reach each
    // word in it: through the whole list when it allows, else the page.
    std::shared_ptr<fcitx::CandidateList> candidateList_;
    bool bulk_ = false;
    // Menu entries past fcitx's own are hotaru's.
    std::vector<fcitx::Action *> menuActions_;
    std::unordered_map<wl_display *, std::unique_ptr<Connection>>
        connections_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::WaylandConnectionCreated>>
        created_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::WaylandConnectionClosed>>
        closed_;
    std::vector<std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>>>
        events_;
    std::unique_ptr<fcitx::EventSource> focusCheck_, panelCheck_;
};

Connection::Connection(Addon *addon, wl_display *display)
    : addon_(addon), display_(display), allowed_(addon->panelAllowed()) {
    Keyboard::loadData(HOTARU_DATADIR);
    keyboard_.setRecent(loadRecent("recent-emoji"),
                        loadRecent("recent-kaomoji"));
    static const wl_registry_listener listener = {
        .global =
            [](void *data, wl_registry *registry, uint32_t name,
               const char *interface, uint32_t version) {
                static_cast<Connection *>(data)->global(registry, name,
                                                         interface, version);
            },
        .global_remove =
            [](void *data, wl_registry *, uint32_t name) {
                static_cast<Connection *>(data)->globalRemove(name);
            },
    };
    registry_ = wl_display_get_registry(display_);
    wl_registry_add_listener(registry_, &listener, this);
    wl_display_flush(display_);
}

Connection::~Connection() {
    hide();
    if (touch_) {
        wl_touch_release(touch_);
    }
    if (pointer_) {
        wl_pointer_release(pointer_);
    }
    if (xdgOutput_) {
        zxdg_output_v1_destroy(xdgOutput_);
    }
    if (panel_) {
        zwp_input_panel_v1_destroy(panel_);
    }
    // The display itself is going away with fcitx's connection; the
    // remaining proxies die with it.
    wl_registry_destroy(registry_);
}

void Connection::globalRemove(uint32_t name) {
    if (!output_ || name != outputName_) {
        return;
    }
    FCITX_LOGC(::hotaru::log, Info) << "output " << name << " gone";
    // The panel is placed on this output; a new one comes with a new
    // size, and global() puts the keyboard back on it.
    hide();
    if (xdgOutput_) {
        zxdg_output_v1_destroy(xdgOutput_);
        xdgOutput_ = nullptr;
    }
    if (wl_proxy_get_version(reinterpret_cast<wl_proxy *>(output_)) >= 3) {
        wl_output_release(output_);
    } else {
        wl_output_destroy(output_);
    }
    output_ = nullptr;
    outputName_ = 0;
    logicalWidth_ = logicalHeight_ = 0;
}

void Connection::global(wl_registry *registry, uint32_t name,
                        const char *interface, uint32_t version) {
    const std::string_view iface(interface);
    if (iface == wl_compositor_interface.name) {
        compositor_ = static_cast<wl_compositor *>(wl_registry_bind(
            registry, name, &wl_compositor_interface, std::min(version, 4u)));
    } else if (iface == wl_shm_interface.name) {
        shm_ = static_cast<wl_shm *>(
            wl_registry_bind(registry, name, &wl_shm_interface, 1));
    } else if (iface == wl_seat_interface.name && !seat_) {
        seat_ = static_cast<wl_seat *>(wl_registry_bind(
            registry, name, &wl_seat_interface, std::min(version, 5u)));
        static const wl_seat_listener listener = {
            .capabilities =
                [](void *data, wl_seat *, uint32_t caps) {
                    static_cast<Connection *>(data)->seatCapabilities(caps);
                },
            .name = [](void *, wl_seat *, const char *) {},
        };
        wl_seat_add_listener(seat_, &listener, this);
    } else if (iface == wl_output_interface.name && !output_) {
        // saren has one screen; the keyboard goes on the first output.
        // KWin takes the screen away and gives a new one across suspend,
        // so this runs again after globalRemove.
        outputName_ = name;
        FCITX_LOGC(::hotaru::log, Info) << "output " << name << " bound";
        output_ = static_cast<wl_output *>(wl_registry_bind(
            registry, name, &wl_output_interface, std::min(version, 2u)));
        static const wl_output_listener listener = {
            .geometry =
                [](void *data, wl_output *, int32_t, int32_t, int32_t, int32_t,
                   int32_t, const char *, const char *, int32_t transform) {
                    static_cast<Connection *>(data)->transform_ = transform;
                    FCITX_LOGC(::hotaru::log, Info)
                        << "output transform " << transform;
                },
            .mode = [](void *, wl_output *, uint32_t, int32_t, int32_t,
                       int32_t) {},
            .done = [](void *data,
                       wl_output *) { static_cast<Connection *>(data)->draw(); },
            .scale =
                [](void *data, wl_output *, int32_t scale) {
                    static_cast<Connection *>(data)->scale_ = scale;
                },
            .name = nullptr,
            .description = nullptr,
        };
        wl_output_add_listener(output_, &listener, this);
    } else if (iface == zxdg_output_manager_v1_interface.name) {
        xdgOutputManager_ = static_cast<zxdg_output_manager_v1 *>(
            wl_registry_bind(registry, name, &zxdg_output_manager_v1_interface,
                             std::min(version, 3u)));
    } else if (iface == zwp_input_panel_v1_interface.name) {
        panel_ = static_cast<zwp_input_panel_v1 *>(
            wl_registry_bind(registry, name, &zwp_input_panel_v1_interface, 1));
        HOTARU_DEBUG() << "input panel available";
        addon_->instance()->userInterfaceManager().updateAvailability();
    }

    if (output_ && xdgOutputManager_ && !xdgOutput_) {
        xdgOutput_ =
            zxdg_output_manager_v1_get_xdg_output(xdgOutputManager_, output_);
        static const zxdg_output_v1_listener listener = {
            .logical_position = [](void *, zxdg_output_v1 *, int32_t,
                                   int32_t) {},
            .logical_size =
                [](void *data, zxdg_output_v1 *, int32_t w, int32_t h) {
                    auto *self = static_cast<Connection *>(data);
                    self->logicalWidth_ = w;
                    self->logicalHeight_ = h;
                    FCITX_LOGC(::hotaru::log, Info)
                        << "output logical size " << w << "x" << h;
                },
            .done = [](void *, zxdg_output_v1 *) {},
            .name = [](void *, zxdg_output_v1 *, const char *) {},
            .description = [](void *, zxdg_output_v1 *, const char *) {},
        };
        zxdg_output_v1_add_listener(xdgOutput_, &listener, this);
    }
    if (panel_ && !surface_) {
        focused_ = addon_->instance()->lastFocusedInputContext() != nullptr;
        show();
    }
}

void Connection::seatCapabilities(uint32_t caps) {
    if ((caps & WL_SEAT_CAPABILITY_TOUCH) && !touch_) {
        touch_ = wl_seat_get_touch(seat_);
        static const wl_touch_listener listener = {
            .down =
                [](void *data, wl_touch *, uint32_t, uint32_t,
                   wl_surface *surface, int32_t id, wl_fixed_t x,
                   wl_fixed_t y) {
                    auto *self = static_cast<Connection *>(data);
                    if (surface != self->rawSurface()) {
                        return;
                    }
                    self->press(id, wl_fixed_to_double(x),
                                wl_fixed_to_double(y));
                },
            .up =
                [](void *data, wl_touch *, uint32_t, uint32_t, int32_t id) {
                    static_cast<Connection *>(data)->lift(id);
                },
            .motion =
                [](void *data, wl_touch *, uint32_t, int32_t id,
                   wl_fixed_t x, wl_fixed_t y) {
                    static_cast<Connection *>(data)->move(
                        id, wl_fixed_to_double(x), wl_fixed_to_double(y));
                },
            .frame = [](void *, wl_touch *) {},
            .cancel =
                [](void *data, wl_touch *) {
                    static_cast<Connection *>(data)->cancel();
                },
            .shape = [](void *, wl_touch *, int32_t, wl_fixed_t,
                        wl_fixed_t) {},
            .orientation = [](void *, wl_touch *, int32_t, wl_fixed_t) {},
        };
        wl_touch_add_listener(touch_, &listener, this);
    }
    if ((caps & WL_SEAT_CAPABILITY_POINTER) && !pointer_) {
        pointer_ = wl_seat_get_pointer(seat_);
        static const wl_pointer_listener listener = {
            .enter =
                [](void *data, wl_pointer *, uint32_t, wl_surface *,
                   wl_fixed_t x, wl_fixed_t y) {
                    auto *self = static_cast<Connection *>(data);
                    self->pointerX_ = wl_fixed_to_double(x);
                    self->pointerY_ = wl_fixed_to_double(y);
                },
            .leave =
                [](void *data, wl_pointer *, uint32_t, wl_surface *) {
                    auto *self = static_cast<Connection *>(data);
                    if (self->pointerDown_) {
                        self->pointerDown_ = false;
                        self->cancel();
                    }
                },
            .motion =
                [](void *data, wl_pointer *, uint32_t, wl_fixed_t x,
                   wl_fixed_t y) {
                    auto *self = static_cast<Connection *>(data);
                    self->pointerX_ = wl_fixed_to_double(x);
                    self->pointerY_ = wl_fixed_to_double(y);
                    if (self->pointerDown_) {
                        self->move(Mouse, self->pointerX_, self->pointerY_);
                    }
                },
            .button =
                [](void *data, wl_pointer *, uint32_t, uint32_t,
                   uint32_t button, uint32_t state) {
                    auto *self = static_cast<Connection *>(data);
                    if (button != 0x110) { // BTN_LEFT
                        return;
                    }
                    if (state == WL_POINTER_BUTTON_STATE_PRESSED) {
                        self->pointerDown_ = true;
                        self->press(Mouse, self->pointerX_, self->pointerY_);
                    } else if (self->pointerDown_) {
                        self->pointerDown_ = false;
                        self->lift(Mouse);
                    }
                },
            .axis = [](void *, wl_pointer *, uint32_t, uint32_t,
                       wl_fixed_t) {},
            .frame = [](void *, wl_pointer *) {},
            .axis_source = [](void *, wl_pointer *, uint32_t) {},
            .axis_stop = [](void *, wl_pointer *, uint32_t, uint32_t) {},
            .axis_discrete = [](void *, wl_pointer *, uint32_t, int32_t) {},
            .axis_value120 = nullptr,
            .axis_relative_direction = nullptr,
        };
        wl_pointer_add_listener(pointer_, &listener, this);
    }
}

void Connection::setFocused(bool focused) {
    if (focused == focused_) {
        return;
    }
    focused_ = focused;
    if (focused) {
        show();
    } else {
        // The hide key lasts until the next text field, not forever.
        userHidden_ = false;
        hide();
    }
    addon_->syncTapWatch();
}

void Connection::setAllowed(bool allowed, bool quietIfFocused) {
    if (allowed == allowed_) {
        return;
    }
    allowed_ = allowed;
    if (!allowed) {
        userHidden_ = false;
        hide();
    } else if (focused_ && quietIfFocused) {
        // Entering tablet mode while a field already holds focus: wait for an
        // explicit tap on the field rather than popping up on the mode toggle.
        userHidden_ = true;
    } else if (focused_) {
        show();
    }
    addon_->syncTapWatch();
}

void Connection::userHide() {
    userHidden_ = true;
    hide();
    addon_->noteUserHide();
    addon_->syncTapWatch();
}

void Connection::userShow() {
    if (!userHidden_) {
        return;
    }
    userHidden_ = false;
    show();
    addon_->syncTapWatch();
}

void Connection::setState(const State &state) {
    keyboard_.setCandidates(state.candidates);
    keyboard_.setLanguage(state.chinese);
    keyboard_.setInputMethods(state.imLabels, state.imCurrent);
    keyboard_.setPad(state.pad);
    privateField_ = state.pad;
    keyboard_.setZhuyin(state.zhuyin);
    keyboard_.setKana(state.kana && !state.pad);
    keyboard_.setHints(state.hints);
    keyboard_.setTerminal(state.terminal && !state.pad);
    keyboard_.setMenu(state.menu);
    draw();
}

void Connection::openPickerPage(int page) {
    keyboard_.openPickerPage(page);
    draw();
}

void Connection::show() {
    if (!focused_ || userHidden_ || !allowed_ || surface_ || !panel_ ||
        !compositor_ || !shm_ || !output_) {
        return;
    }
    theme_ = Theme::load();
    keyboard_.setFont(theme_.font);
    keyboard_.reset();
    surface_ = std::make_unique<fcitx::wayland::WlSurface>(
        wl_compositor_create_surface(compositor_));
    panelSurface_ =
        zwp_input_panel_v1_get_input_panel_surface(panel_, rawSurface());
    zwp_input_panel_surface_v1_set_toplevel(
        panelSurface_, output_,
        ZWP_INPUT_PANEL_SURFACE_V1_POSITION_CENTER_BOTTOM);
    width_ = height_ = 0;
    draw();
    HOTARU_DEBUG() << "shown";
}

void Connection::hide() {
    repeat_.reset();
    longPress_.reset();
    fingers_.clear();
    pointerDown_ = false;
    if (panelSurface_) {
        zwp_input_panel_surface_v1_destroy(panelSurface_);
        panelSurface_ = nullptr;
    }
    if (surface_) {
        surface_.reset();
        wl_display_flush(display_);
        HOTARU_DEBUG() << "hidden";
    }
    retireBuffers();
}

void Connection::retireBuffers() {
    for (auto *buffer : buffers_) {
        if (buffer->busy) {
            buffer->retired = true;
        } else {
            delete buffer;
        }
    }
    buffers_.clear();
}

Buffer *Connection::acquireBuffer(int width, int height) {
    if (!buffers_.empty() &&
        (buffers_[0]->width != width || buffers_[0]->height != height)) {
        retireBuffers();
    }
    for (auto *buffer : buffers_) {
        if (!buffer->busy) {
            return buffer;
        }
    }
    auto *buffer = Buffer::create(shm_, width, height);
    if (buffer) {
        buffers_.push_back(buffer);
    }
    return buffer;
}

void Connection::draw() {
    if (!surface_ || frame_) {
        return;
    }
    // Once per turn of the event loop, however many things changed in it: a
    // key is a press and a release through the input method, and what the
    // input method shows between them must not reach the screen.
    frame_ = addon_->instance()->eventLoop().addDeferEvent(
        [this](fcitx::EventSource *) {
            drawFrame();
            frame_.reset();
            return true;
        });
}

void Connection::drawFrame() {
    if (!surface_) {
        return;
    }
    const int lw = logicalWidth_ > 0 ? logicalWidth_ : 1280;
    const int lh = logicalHeight_ > 0 ? logicalHeight_ : 800;
    // Tall enough for a thumb, short enough to leave the text visible on
    // the Pocket's small screen, the strip included.
    const int w = lw;
    const int h = std::min(int(lh * 0.38), int(lw * 0.34));
    if (w != width_ || h != height_) {
        width_ = w;
        height_ = h;
        keyboard_.resize(w, h);
        FCITX_LOGC(::hotaru::log, Info) << "panel " << w << "x" << h;
    }

    auto *buffer = acquireBuffer(w * scale_, h * scale_);
    if (!buffer) {
        HOTARU_WARN() << "cannot allocate a buffer";
        return;
    }
    auto *image = cairo_image_surface_create_for_data(
        static_cast<unsigned char *>(buffer->data), CAIRO_FORMAT_ARGB32,
        w * scale_, h * scale_, w * scale_ * 4);
    auto *cr = cairo_create(image);
    // A reused buffer still has the last frame on it.
    cairo_set_operator(cr, CAIRO_OPERATOR_CLEAR);
    cairo_paint(cr);
    cairo_set_operator(cr, CAIRO_OPERATOR_OVER);
    cairo_scale(cr, scale_, scale_);
    keyboard_.paint(cr, theme_);
    cairo_destroy(cr);
    cairo_surface_destroy(image);

    auto *surface = rawSurface();
    wl_surface_set_buffer_scale(surface, scale_);
    buffer->busy = true;
    wl_surface_attach(surface, buffer->buffer, 0, 0);
    wl_surface_damage(surface, 0, 0, w, h);
    wl_surface_commit(surface);
    wl_display_flush(display_);
}

void Connection::press(int32_t id, double x, double y) {
    addon_->touched();
    // While the alternates are up, the finger holding them is the only one
    // that counts.
    if (keyboard_.popupOpen()) {
        return;
    }
    // A key still under an earlier finger types now, in the order the
    // fingers landed. Shift and space are held on purpose, so they stay.
    for (auto &[other, finger] : fingers_) {
        if (finger.done || !keyboard_.isChar(finger.key)) {
            continue;
        }
        if (longPressFinger_ == other) {
            longPress_.reset();
        }
        perform(keyboard_.release(finger.key));
        finger.done = true;
    }
    const int key = keyboard_.keyAt(x, y);
    countPress(id, key, x, y);
    fingers_[id] = {key, x, x};
    keyboard_.hold(key);
    if (const uint32_t sym = keyboard_.repeatSym(key)) {
        if (const uint32_t mods = keyboard_.takeModifiers()) {
            addon_->chord(sym, mods);
        } else {
            addon_->type(sym);
            startRepeat(id, sym);
        }
    } else if (keyboard_.isSpace(key)) {
        keyboard_.dragSpace(x);
    } else if (keyboard_.isShift(key)) {
        keyboard_.shiftDown();
    } else if (keyboard_.isCtrl(key)) {
        keyboard_.ctrlDown();
    } else if (keyboard_.isAlt(key)) {
        keyboard_.altDown();
    } else if (keyboard_.isFlick(key)) {
        keyboard_.flickStart(key, x, y);
    }
    if (keyboard_.longPresses(key)) {
        startLongPress(id);
    }
    draw();
}

void Connection::forgetPresses() {
    pressed_.clear();
    erased_.clear();
    differing_ = 0;
    retyping_ = false;
}

void Connection::countErase() {
    // Under mozc one ⌫ takes back a whole kana, not one key.
    if (pressed_.empty() || !keyboard_.composing() || keyboard_.kana()) {
        forgetPresses();
        return;
    }
    if (retyping_) {
        erased_.clear();
        differing_ = 0;
        retyping_ = false;
    }
    erased_.push_back(pressed_.back());
    pressed_.pop_back();
    erasedAt_ = fcitx::now(CLOCK_MONOTONIC);
}

void Connection::countPress(int32_t id, int key, double x, double y) {
    if (keyboard_.repeats(key)) {
        countErase();
        return;
    }
    const auto at = keyboard_.landing(key, x, y);
    if (!at || id == Mouse || privateField_) {
        forgetPresses();
        return;
    }
    // The composition ended, or what was erased has gone stale.
    constexpr uint64_t StaleErase = 5000000;
    if (pressed_.empty() ? fcitx::now(CLOCK_MONOTONIC) - erasedAt_ > StaleErase
                         : !keyboard_.composing()) {
        forgetPresses();
    }
    static const char *const rotations[] = {"0", "90", "180", "270"};
    const char *rotation = rotations[transform_ & 3];
    touches_.add(at->page, rotation, at->key, at->dx, at->dy);
    // What was erased and typed again, position by position. One key changed
    // and it's next to the old one: that key was a miss. More than one
    // changed: a different word.
    if (!erased_.empty()) {
        const Pressed was = erased_.back();
        erased_.pop_back();
        retyping_ = true;
        if (was.key != key) {
            differing_++;
            miss_ = was;
            missedTo_ = {key, *at};
        }
        if (erased_.empty()) {
            if (differing_ == 1 && miss_.at.page == missedTo_.at.page &&
                keyboard_.adjacent(miss_.key, missedTo_.key)) {
                touches_.addCorrection(miss_.at.page, rotation, miss_.at.key,
                                       missedTo_.at.key, miss_.at.dx,
                                       miss_.at.dy);
            }
            differing_ = 0;
            retyping_ = false;
        }
    }
    pressed_.push_back({key, *at});
}

void Connection::move(int32_t id, double x, double y) {
    auto it = fingers_.find(id);
    if (it == fingers_.end() || it->second.done) {
        return;
    }
    auto &finger = it->second;
    finger.x = x;
    // A swipe across the emoji: the next or previous screenful. The finger
    // types nothing after.
    if (keyboard_.inPicker() && keyboard_.isCell(finger.key) &&
        std::abs(x - finger.startX) > keyboard_.cellWidth() * 0.6) {
        keyboard_.unhold(finger.key);
        keyboard_.turnPickerPage(x < finger.startX ? 1 : -1);
        finger.done = true;
        draw();
        return;
    }
    if (finger.popup) {
        keyboard_.popupMove(x, y);
        draw();
        return;
    }
    if (keyboard_.isFlick(finger.key)) {
        keyboard_.flickMove(x, y);
        draw();
        return;
    }
    if (keyboard_.isSpace(finger.key)) {
        // Sliding along space moves the cursor, as on a phone.
        for (auto sym : keyboard_.dragSpace(x)) {
            addon_->type(sym);
        }
        return;
    }
    int key = keyboard_.keyAt(x, y);
    // Sliding off backspace stops deleting, and lands on nothing.
    if (keyboard_.repeats(key) && key != finger.key) {
        key = -1;
    }
    if (key == finger.key) {
        return;
    }
    // Sliding to the neighbouring key picks that one instead.
    if (repeatFinger_ == id) {
        repeat_.reset();
    }
    if (longPressFinger_ == id) {
        longPress_.reset();
    }
    if (keyboard_.isShift(finger.key)) {
        keyboard_.shiftLeave();
    }
    if (keyboard_.isCtrl(finger.key)) {
        keyboard_.ctrlLeave();
    }
    if (keyboard_.isAlt(finger.key)) {
        keyboard_.altLeave();
    }
    keyboard_.unhold(finger.key);
    finger.key = key;
    keyboard_.hold(key);
    if (keyboard_.longPresses(key)) {
        startLongPress(id);
    }
    draw();
}

void Connection::lift(int32_t id) {
    auto it = fingers_.find(id);
    if (it == fingers_.end()) {
        return;
    }
    const auto finger = it->second;
    fingers_.erase(it);
    if (repeatFinger_ == id) {
        repeat_.reset();
    }
    if (longPressFinger_ == id) {
        longPress_.reset();
    }
    keyboard_.unhold(finger.key);
    if (finger.done) {
        draw();
        return;
    }
    if (finger.popup) {
        auto text = keyboard_.closePopup();
        if (keyboard_.isLang(finger.key)) {
            addon_->switchInputMethod(keyboard_.popupPicked());
            draw();
            return;
        }
        if (text.empty()) {
            // Lifted without sliding into the row: a plain tap.
            perform(keyboard_.release(finger.key));
            draw();
            return;
        }
        if (text == "\n") {
            addon_->newline();
            draw();
            return;
        }
        // A symbol types like the key it stands for, so rime still turns it
        // full width; letters and the rest go in as they are. Under 注音 rime
        // would read a digit or / as a symbol, so those go in as they are too.
        if (!keyboard_.zhuyin() && text.size() == 1 &&
            !std::isalpha(static_cast<unsigned char>(text[0]))) {
            addon_->type(static_cast<unsigned char>(text[0]));
        } else {
            addon_->commitText(text);
        }
        draw();
        return;
    }
    const auto action = keyboard_.release(finger.key);
    if (action.hide) {
        // Unmapping is all it takes, as in plasma-keyboard: KWin drops a
        // panel without a buffer. Telling KWin to deactivate doesn't stick
        // while the text field keeps focus.
        userHide();
        return;
    }
    perform(action);
    draw();
}

void Connection::perform(const Keyboard::Action &action) {
    // Each of these may change what the strip shows; fcitx calls back into
    // update(), which redraws.
    if (action.eraseFirst) {
        addon_->type(0xff08);
    }
    for (const char c : action.romaji) {
        addon_->type(static_cast<unsigned char>(c));
    }
    if (action.sym) {
        if (action.mods) {
            addon_->chord(action.sym, action.mods);
        } else {
            addon_->type(action.sym);
        }
    }
    if (!action.text.empty()) {
        addon_->commitText(action.text);
    }
    if (action.recentChanged) {
        saveRecent(keyboard_.recentEmoji(), keyboard_.recentKaomoji());
    }
    if (action.candidate >= 0) {
        addon_->selectCandidate(action.candidate);
    }
    if (action.toggleLanguage) {
        addon_->toggleLanguage();
    }
    if (action.menuItem >= 0) {
        addon_->activateMenuItem(action.menuItem);
    }
    if (action.menuOpened) {
        addon_->refresh();
    }
}

void Connection::cancel() {
    repeat_.reset();
    longPress_.reset();
    for (auto &[id, finger] : fingers_) {
        keyboard_.unhold(finger.key);
    }
    fingers_.clear();
    keyboard_.closePopup();
    keyboard_.release(-1);
    keyboard_.shiftLeave();
    keyboard_.ctrlLeave();
    keyboard_.altLeave();
    draw();
}

void Connection::startRepeat(int32_t id, uint32_t sym) {
    auto &loop = addon_->instance()->eventLoop();
    repeatFinger_ = id;
    repeat_ = loop.addTimeEvent(
        CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + 400000, 0,
        [this, sym](fcitx::EventSourceTime *source, uint64_t) {
            if (sym == 0xff08) {
                countErase();
            }
            addon_->type(sym);
            source->setNextInterval(60000);
            source->setOneShot();
            return true;
        });
}

void Connection::startLongPress(int32_t id) {
    auto &loop = addon_->instance()->eventLoop();
    longPressFinger_ = id;
    // Gboard's default: long enough not to catch a slow tap.
    longPress_ = loop.addTimeEvent(
        CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + 350000, 0,
        [this, id](fcitx::EventSourceTime *, uint64_t) {
            longPress(id);
            return true;
        });
}

void Connection::longPress(int32_t id) {
    auto it = fingers_.find(id);
    if (it == fingers_.end() || it->second.done) {
        return;
    }
    auto &finger = it->second;
    keyboard_.openPopup(finger.key);
    finger.popup = true;
    draw();
}

Addon::Addon(fcitx::Instance *instance) : instance_(instance) {
    const char *sessionClass = std::getenv("XDG_SESSION_CLASS");
    greeter_ = sessionClass && std::string_view(sessionClass) == "greeter";
    tap_.setWakeCallback([this]() { showVirtualKeyboard(); });
    initSessionWatch();

    auto *wl = wayland();
    if (!wl) {
        return;
    }
    created_ = wl->call<fcitx::IWaylandModule::addConnectionCreatedCallback>(
        [this](const std::string &, wl_display *display,
               fcitx::FocusGroup *) {
            connections_[display] = std::make_unique<Connection>(this, display);
        });
    closed_ = wl->call<fcitx::IWaylandModule::addConnectionClosedCallback>(
        [this](const std::string &, wl_display *display) {
            connections_.erase(display);
            syncTapWatch();
            instance_->userInterfaceManager().updateAvailability();
        });

    // Moving focus to a new text field clears the hide state. While focus
    // stays in the same field, KWin re-sends surrounding_text on every
    // text-input-v3 commit (window resize after hiding, page scroll, or a real
    // tap), so only a confirmed touchscreen tap brings a hidden panel back.
    events_.push_back(instance_->watchEvent(
        fcitx::EventType::InputContextFocusIn,
        fcitx::EventWatcherPhase::PostInputMethod, [this](fcitx::Event &) {
            showVirtualKeyboard();
        }));
    events_.push_back(instance_->watchEvent(
        fcitx::EventType::InputContextSurroundingTextUpdated,
        fcitx::EventWatcherPhase::PostInputMethod, [this](fcitx::Event &) {
            bool waiting = false;
            for (const auto &[display, conn] : connections_) {
                if (conn->waitingForTap()) {
                    waiting = true;
                    break;
                }
            }
            if (waiting && tap_.shouldWake(hiddenAt_)) {
                showVirtualKeyboard();
            }
        }));
    // Map the panel only while a text field has focus. Focus out comes
    // before the next focus in when it moves between fields, so look once
    // things have settled.
    events_.push_back(instance_->watchEvent(
        fcitx::EventType::InputContextFocusIn,
        fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::Event &event) {
            auto *ic =
                static_cast<fcitx::InputContextEvent &>(event).inputContext();
            const bool lockField =
                ic && ic->program() == "kscreenlocker_greet";
            if (lockField != lockScreenField_) {
                lockScreenField_ = lockField;
                updateAllowed(false);
            }
            setFocused(true);
        }));
    // What each field says it is, to see which ones admit to taking
    // several lines.
    events_.push_back(instance_->watchEvent(
        fcitx::EventType::InputContextCapabilityChanged,
        fcitx::EventWatcherPhase::PostInputMethod, [](fcitx::Event &event) {
            auto *ic = static_cast<fcitx::InputContextEvent &>(event)
                           .inputContext();
            FCITX_LOGC(::hotaru::log, Info)
                << "field " << ic->program() << " caps 0x" << std::hex
                << ic->capabilityFlags().toInteger() << std::dec;
        }));
    events_.push_back(instance_->watchEvent(
        fcitx::EventType::InputContextFocusOut,
        fcitx::EventWatcherPhase::PostInputMethod, [this](fcitx::Event &) {
            focusCheck_ = instance_->eventLoop().addDeferEvent(
                [this](fcitx::EventSource *) {
                    setFocused(instance_->lastFocusedInputContext() !=
                               nullptr);
                    focusCheck_.reset();
                    return true;
                });
        }));
    // Which language the keys type in, and rime's switches, change with the
    // focused field and the input method.
    // The field says it's a password only once focused: the content type
    // comes after the focus.
    for (auto type : {fcitx::EventType::InputContextFocusIn,
                      fcitx::EventType::InputContextSwitchInputMethod,
                      fcitx::EventType::InputContextUpdateUI,
                      fcitx::EventType::InputContextCapabilityChanged}) {
        events_.push_back(instance_->watchEvent(
            type, fcitx::EventWatcherPhase::PostInputMethod,
            [this](fcitx::Event &) { refresh(); }));
    }
    // A key from a real keyboard hands things back to classicui, as fcitx's
    // own D-Bus virtual keyboard does.
    events_.push_back(instance_->watchEvent(
        fcitx::EventType::InputContextKeyEvent,
        fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::Event &event) {
            auto &keyEvent = static_cast<fcitx::KeyEvent &>(event);
            if (keyEvent.origKey().states().test(fcitx::KeyState::Virtual) ||
                fcitx::now(CLOCK_MONOTONIC) < uinputUntil_) {
                return;
            }
            instance_->setInputMethodMode(
                fcitx::InputMethodMode::PhysicalKeyboard);
        }));
}

Addon::~Addon() = default;

void Addon::initSessionWatch() {
    if (greeter_) {
        return;
    }
    auto *d = dbus();
    if (!d) {
        return;
    }
    auto *bus = d->call<fcitx::IDBusModule::bus>();
    if (!bus) {
        return;
    }
    // Desktop sessions under KWin stay out of the way in laptop mode unless
    // the screen is locked; non-KWin compositors have no TabletModeManager
    // and fall back to always allowing the panel.
    kwinManaged_ = !bus->serviceOwner("org.kde.KWin", 100000).empty();
    if (kwinManaged_) {
        queryTabletMode();
        queryScreenLocked();
    }
    dbusSlots_.push_back(bus->addMatch(
        fcitx::dbus::MatchRule("org.kde.KWin", "/org/kde/KWin",
                               "org.kde.KWin.TabletModeManager",
                               "tabletModeChanged"),
        [this](fcitx::dbus::Message &msg) {
            bool on = false;
            if (msg >> on) {
                kwinManaged_ = true;
                setTabletMode(on);
            }
            return true;
        }));
    dbusSlots_.push_back(bus->addMatch(
        fcitx::dbus::MatchRule("org.freedesktop.ScreenSaver", "",
                               "org.freedesktop.ScreenSaver", "ActiveChanged"),
        [this](fcitx::dbus::Message &msg) {
            bool locked = false;
            if (msg >> locked) {
                setScreenLocked(locked);
            }
            return true;
        }));
    dbusSlots_.push_back(bus->addMatch(
        fcitx::dbus::MatchRule("org.freedesktop.DBus", "/org/freedesktop/DBus",
                               "org.freedesktop.DBus", "NameOwnerChanged"),
        [this](fcitx::dbus::Message &msg) {
            std::string name, oldOwner, newOwner;
            if (!(msg >> name >> oldOwner >> newOwner)) {
                return true;
            }
            if (name == "org.kde.KWin") {
                kwinManaged_ = !newOwner.empty();
                if (kwinManaged_) {
                    queryTabletMode();
                } else {
                    updateAllowed(false);
                }
            } else if (name == "org.freedesktop.ScreenSaver" &&
                       !newOwner.empty()) {
                queryScreenLocked();
            }
            return true;
        }));
}

void Addon::queryTabletMode() {
    auto *d = dbus();
    auto *bus = d ? d->call<fcitx::IDBusModule::bus>() : nullptr;
    if (!bus) {
        return;
    }
    auto call = bus->createMethodCall("org.kde.KWin", "/org/kde/KWin",
                                      "org.freedesktop.DBus.Properties", "Get");
    call << "org.kde.KWin.TabletModeManager" << "tabletMode";
    queryTabletSlot_ = call.callAsync(0, [this](fcitx::dbus::Message &reply) {
        if (!reply.isError()) {
            fcitx::dbus::Variant v;
            if ((reply >> v) && v.signature() == "b") {
                setTabletMode(v.dataAs<bool>());
            }
        }
        return true;
    });
}

void Addon::queryScreenLocked() {
    auto *d = dbus();
    auto *bus = d ? d->call<fcitx::IDBusModule::bus>() : nullptr;
    if (!bus) {
        return;
    }
    auto call = bus->createMethodCall("org.freedesktop.ScreenSaver",
                                      "/ScreenSaver",
                                      "org.freedesktop.ScreenSaver",
                                      "GetActive");
    queryLockSlot_ = call.callAsync(0, [this](fcitx::dbus::Message &reply) {
        bool locked = false;
        if (!reply.isError() && (reply >> locked)) {
            setScreenLocked(locked);
        }
        return true;
    });
}

void Addon::setTabletMode(bool on) {
    if (tabletMode_ == on) {
        return;
    }
    tabletMode_ = on;
    FCITX_LOGC(::hotaru::log, Info) << "tablet mode " << on;
    updateAllowed(on);
}

void Addon::setScreenLocked(bool locked) {
    if (screenLocked_ == locked) {
        return;
    }
    screenLocked_ = locked;
    FCITX_LOGC(::hotaru::log, Info) << "screen locked " << locked;
    updateAllowed(false);
}

void Addon::updateAllowed(bool quietIfFocused) {
    const bool allowed = panelAllowed();
    for (auto &[display, conn] : connections_) {
        conn->setAllowed(allowed, quietIfFocused);
    }
}

void Addon::syncTapWatch() {
    bool watch = false;
    for (const auto &[display, conn] : connections_) {
        if (conn->waitingForTap()) {
            watch = true;
            break;
        }
    }
    tap_.setWatching(instance_->eventLoop(), watch);
}

void Addon::noteUserHide() {
    hiddenAt_ = fcitx::now(CLOCK_MONOTONIC);
    tap_.resetGesture();
}

void Addon::setFocused(bool focused) {
    if (!focused && lockScreenField_) {
        lockScreenField_ = false;
        updateAllowed(false);
    }
    for (auto &[display, conn] : connections_) {
        conn->setFocused(focused);
    }
}

bool Addon::available() {
    for (auto &[display, conn] : connections_) {
        if (conn->hasPanel()) {
            return true;
        }
    }
    return false;
}

bool Addon::isVirtualKeyboardVisible() const {
    for (const auto &[display, conn] : connections_) {
        if (conn->shown()) {
            return true;
        }
    }
    return false;
}

void Addon::showVirtualKeyboard() {
    for (auto &[display, conn] : connections_) {
        conn->userShow();
    }
}

void Addon::update(fcitx::UserInterfaceComponent component,
                   fcitx::InputContext *) {
    if (component == fcitx::UserInterfaceComponent::InputPanel &&
        !panelCheck_) {
        // Once per turn of the event loop, as with drawing: reading the
        // whole candidate list on every press and release adds up.
        panelCheck_ = instance_->eventLoop().addDeferEvent(
            [this](fcitx::EventSource *) {
                refresh();
                panelCheck_.reset();
                return true;
            });
    }
}

void Addon::touched() {
    if (instance_->inputMethodMode() ==
        fcitx::InputMethodMode::OnScreenKeyboard) {
        return;
    }
    HOTARU_DEBUG() << "on-screen keyboard mode";
    instance_->setInputMethodMode(fcitx::InputMethodMode::OnScreenKeyboard);
    // Whatever classicui was showing moves into the strip.
    if (auto *ic = instance_->lastFocusedInputContext()) {
        ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel,
                                true);
    }
}

std::vector<fcitx::Action *>
Addon::menuActions(fcitx::InputContext *ic) {
    std::vector<fcitx::Action *> result;
    std::function<void(const std::vector<fcitx::Action *> &, bool)> collect =
        [&](const std::vector<fcitx::Action *> &actions, bool rimeSchemas) {
            bool first = true;
            for (auto *action : actions) {
                if (action->isSeparator()) {
                    continue;
                }
                const auto &name = action->name();
                // Deploying and syncing are maintenance, not something to
                // tap by accident while typing.
                if (name == "fcitx-rime-deploy" || name == "fcitx-rime-sync") {
                    continue;
                }
                // rime's schema menu opens with "Latin Mode", rime's own
                // English, a second one beside the 中/EN key's. Two English
                // modes are easy to mix up; leave it to the key.
                if (rimeSchemas && first) {
                    first = false;
                    continue;
                }
                // An action with a menu (rime's schemas, say) is a heading;
                // what's under it are the switches.
                if (auto *menu = action->menu()) {
                    collect(menu->actions(), name == "fcitx-rime-im");
                } else if (!action->shortText(ic).empty()) {
                    result.push_back(action);
                }
            }
        };
    collect(ic->statusArea().allActions(), false);
    return result;
}

void Addon::refresh() {
    State state;
    auto *ic = instance_->lastFocusedInputContext();
    if (ic) {
        const auto *entry = instance_->inputMethodEntry(ic);
        state.chinese = entry && !entry->isKeyboard();
        const bool rime = entry && entry->uniqueName() == "rime";
        state.kana = entry && entry->uniqueName() == "mozc";
        // rime's schema now, by its name, e.g. 注音·臺灣正體.
        std::string schema;
        if (rime) {
            if (auto *engine = instance_->inputMethodEngine(ic)) {
                schema = engine->subMode(*entry, *ic);
            }
            auto schemas = rimeSchemas(ic);
            if (!schemas.empty()) {
                rimeSchemaNames_.clear();
                for (const auto &[name, action] : schemas) {
                    rimeSchemaNames_.push_back(name);
                }
            }
        }
        state.zhuyin = schema.find("注音") != std::string::npos;
        choices_.clear();
        const auto &group = instance_->inputMethodManager().currentGroup();
        for (const auto &item : group.inputMethodList()) {
            const auto *e =
                instance_->inputMethodManager().entry(item.name());
            if (!e) {
                continue;
            }
            if (e->uniqueName() == "rime" && !rimeSchemaNames_.empty()) {
                // One label per schema: 小鶴雙拼 is 中, 注音 is 注.
                for (const auto &name : rimeSchemaNames_) {
                    if (e == entry && name == schema) {
                        state.imCurrent = state.imLabels.size();
                    }
                    state.imLabels.push_back(
                        name.find("注音") != std::string::npos ? "注" : "拼");
                    choices_.push_back({e->uniqueName(), name});
                }
                if (e == entry && state.imCurrent < 0) {
                    // On rime's own English, or a schema we didn't list.
                    state.imCurrent = state.imLabels.size() - 1;
                }
                continue;
            }
            if (e == entry) {
                state.imCurrent = state.imLabels.size();
            }
            // Their own labels read backwards here: rime says ㄓ, chewing 酷.
            static const std::map<std::string, std::string> names = {
                {"rime", "拼"}, {"chewing", "注"}, {"mozc", "あ"}};
            auto it = names.find(e->uniqueName());
            state.imLabels.push_back(e->isKeyboard()    ? "EN"
                                     : it != names.end() ? it->second
                                                         : e->label());
            choices_.push_back({e->uniqueName(), ""});
        }
        // Passwords and digits get the number pad. KDE's lock screen marks
        // its field only as sensitive, not as a password.
        const auto caps = ic->capabilityFlags();
        state.pad = caps.test(fcitx::CapabilityFlag::Password) ||
                    caps.test(fcitx::CapabilityFlag::Sensitive) ||
                    caps.test(fcitx::CapabilityFlag::Digit) ||
                    caps.test(fcitx::CapabilityFlag::Number) ||
                    caps.test(fcitx::CapabilityFlag::Dialable);

        static const std::set<std::string> termApps = {
            "org.kde.konsole",
            "konsole",
            "org.kde.kwi",
            "kwi",
            "com.mitchellh.ghostty",
            "ghostty",
            "kitty",
            "foot",
            "footclient",
            "Alacritty",
            "org.wezfurlong.wezterm",
            "xterm",
        };
        const auto &prog = ic->program();
        const bool lockField = prog == "kscreenlocker_greet";
        if (lockField != lockScreenField_) {
            lockScreenField_ = lockField;
            updateAllowed(false);
        }
        if (!prog.empty() && prog != lastProgram_) {
            lastProgram_ = prog;
            termOverride_ = -1;
        }
        const bool autoTerm = caps.test(fcitx::CapabilityFlag::Terminal) ||
                              termApps.count(prog) > 0;
        state.terminal = termOverride_ >= 0 ? (termOverride_ != 0) : autoTerm;

        menuActions_ = menuActions(ic);
        extraMenu_.clear();
        for (auto *action : menuActions_) {
            state.menu.push_back(
                {action->shortText(ic),
                 action->isCheckable() && action->isChecked(ic)});
        }
        if (state.chinese && !state.zhuyin) {
            state.menu.push_back({"双拼提示", hints_});
            extraMenu_.push_back(ExtraItem::Hints);
        }
        state.menu.push_back({"终端列", state.terminal});
        extraMenu_.push_back(ExtraItem::Terminal);
        if (state.terminal) {
            state.menu.push_back({"表情", false});
            extraMenu_.push_back(ExtraItem::Emoji);
            state.menu.push_back({"颜文字", false});
            extraMenu_.push_back(ExtraItem::Kaomoji);
        }
        // The hints are 小鶴雙拼's; other input methods have their own keys.
        state.hints = hints_ && rime && !state.zhuyin;

        // Candidates only while fcitx has handed them to us; in physical
        // keyboard mode they're classicui's.
        candidateList_.reset();
        bulk_ = false;
        if (instance_->inputMethodMode() ==
            fcitx::InputMethodMode::OnScreenKeyboard) {
            auto &panel = ic->inputPanel();
            state.candidates.preedit =
                instance_->outputFilter(ic, panel.preedit()).toString();
            if (auto list = panel.candidateList()) {
                candidateList_ = list;
                auto add = [&](const fcitx::CandidateWord &candidate) {
                    state.candidates.words.push_back(
                        instance_->outputFilter(ic, candidate.text())
                            .toString());
                };
                // The whole list, not just rime's page of five, so the
                // strip can fill its width. rime doesn't know how long it
                // is and throws past the end.
                if (auto *all = list->toBulk()) {
                    bulk_ = true;
                    const int total = all->totalSize();
                    const int limit = total >= 0 ? std::min(total, 60) : 60;
                    for (int i = 0; i < limit; i++) {
                        try {
                            add(all->candidateFromAll(i));
                        } catch (...) {
                            break;
                        }
                    }
                } else {
                    for (int i = 0; i < list->size(); i++) {
                        add(list->candidate(i));
                    }
                }
                // Space picks the cursor's candidate; the page's own index
                // is its index in the whole list when the page is the first.
                const int cursor = list->cursorIndex();
                state.candidates.cursor = cursor >= 0 ? cursor : 0;
                if (bulk_) {
                    if (auto *pageable = list->toPageable();
                        pageable && pageable->currentPage() > 0) {
                        state.candidates.cursor +=
                            pageable->currentPage() * list->size();
                    }
                }
            }
        }
    }
    for (auto &[display, conn] : connections_) {
        conn->setState(state);
    }
    state_ = std::move(state);
}

void Addon::type(uint32_t sym) {
    auto *ic = instance_->lastFocusedInputContext();
    if (!ic) {
        return;
    }
    // Through the input method, so rime gets the letters. Marked virtual so
    // the watcher above doesn't take it for a physical keyboard.
    const fcitx::Key key(static_cast<fcitx::KeySym>(sym),
                         fcitx::KeyStates(fcitx::KeyState::Virtual));
    fcitx::KeyEvent press(ic, key, false);
    if (!ic->keyEvent(press)) {
        // Nobody wanted it: straight to the app. The wayland frontend turns
        // a key without a keycode into zwp_input_method_context_v1.keysym,
        // which is what the lock screen's password field reads.
        ic->forwardKey(fcitx::Key(static_cast<fcitx::KeySym>(sym)));
    }
    fcitx::KeyEvent release(ic, key, true);
    ic->keyEvent(release);
}

void Addon::selectCandidate(int index) {
    auto *ic = instance_->lastFocusedInputContext();
    if (!ic || !candidateList_ || index < 0) {
        return;
    }
    // Hold on: selecting replaces the list under us.
    auto list = candidateList_;
    try {
        if (bulk_) {
            list->toBulk()->candidateFromAll(index).select(ic);
        } else if (index < list->size()) {
            list->candidate(index).select(ic);
        }
    } catch (...) {
    }
}

void Addon::commitText(const std::string &text) {
    auto *ic = instance_->lastFocusedInputContext();
    if (!ic) {
        return;
    }
    if (candidateList_ && !state_.candidates.words.empty()) {
        selectCandidate(state_.candidates.cursor);
    }
    ic->commitString(text);
}

void Addon::newline() {
    // The line break goes in as text, which no app reads as send. Neither
    // the Multiline hint (Telegram and Chrome don't set it) nor Shift+Enter
    // (KWin drops the shift on its way to text-input-v3 clients) works.
    commitText("\n");
}

std::vector<std::pair<std::string, fcitx::Action *>>
Addon::rimeSchemas(fcitx::InputContext *ic) {
    std::vector<std::pair<std::string, fcitx::Action *>> result;
    for (auto *action : ic->statusArea().allActions()) {
        auto *menu = action->menu();
        if (action->name() != "fcitx-rime-im" || !menu) {
            continue;
        }
        bool first = true;
        for (auto *schema : menu->actions()) {
            if (schema->isSeparator()) {
                continue;
            }
            // Latin Mode, rime's own English, heads the list.
            if (first) {
                first = false;
                continue;
            }
            // Deploy and sync sit under the same menu, after a separator.
            const auto &name = schema->name();
            if (name == "fcitx-rime-deploy" || name == "fcitx-rime-sync") {
                continue;
            }
            result.emplace_back(schema->shortText(ic), schema);
        }
    }
    return result;
}

void Addon::switchInputMethod(int index) {
    auto *ic = instance_->lastFocusedInputContext();
    if (!ic || index < 0 || size_t(index) >= choices_.size()) {
        return;
    }
    const auto choice = choices_[index];
    instance_->setCurrentInputMethod(ic, choice.im, false);
    if (choice.schema.empty()) {
        return;
    }
    for (const auto &[name, action] : rimeSchemas(ic)) {
        if (name == choice.schema) {
            action->activate(ic);
            break;
        }
    }
    refresh();
}

void Addon::toggleLanguage() {
    // Between the keyboard layout and rime, the way Win+Space does on saren.
    instance_->toggle();
}

void Addon::chord(uint32_t sym, uint32_t mods) {
    auto *ic = instance_->lastFocusedInputContext();
    if (!ic) {
        return;
    }
    uinputUntil_ = fcitx::now(CLOCK_MONOTONIC) + 100000;
    if (uinput_.send(sym, mods)) {
        return;
    }
    // Fallback when /dev/uinput is unavailable (e.g. unconfigured host):
    // works on D-Bus IM clients, or sends ASCII control bytes in terminals.
    uinputUntil_ = 0;
    if (state_.terminal && mods == Keyboard::ModCtrl && sym >= 'a' &&
        sym <= 'z') {
        ic->commitString(std::string(1, char(sym - 'a' + 1)));
        return;
    }
    fcitx::KeyStates states;
    if (mods & Keyboard::ModShift) {
        states |= fcitx::KeyState::Shift;
    }
    if (mods & Keyboard::ModCtrl) {
        states |= fcitx::KeyState::Ctrl;
    }
    if (mods & Keyboard::ModAlt) {
        states |= fcitx::KeyState::Alt;
    }
    ic->forwardKey(fcitx::Key(static_cast<fcitx::KeySym>(sym), states));
}

void Addon::activateMenuItem(int index) {
    auto *ic = instance_->lastFocusedInputContext();
    if (!ic || index < 0) {
        return;
    }
    if (size_t(index) < menuActions_.size()) {
        menuActions_[index]->activate(ic);
        refresh();
        return;
    }
    const size_t extraIdx = size_t(index) - menuActions_.size();
    if (extraIdx >= extraMenu_.size()) {
        return;
    }
    switch (extraMenu_[extraIdx]) {
    case ExtraItem::Hints:
        hints_ = !hints_;
        refresh();
        break;
    case ExtraItem::Terminal:
        termOverride_ = state_.terminal ? 0 : 1;
        refresh();
        break;
    case ExtraItem::Emoji:
    case ExtraItem::Kaomoji: {
        const int page = extraMenu_[extraIdx] == ExtraItem::Emoji ? 1 : 2;
        for (auto &[display, conn] : connections_) {
            conn->openPickerPage(page);
        }
        break;
    }
    }
}

class Factory : public fcitx::AddonFactory {
public:
    fcitx::AddonInstance *create(fcitx::AddonManager *manager) override {
        return new Addon(manager->instance());
    }
};

} // namespace hotaru

FCITX_ADDON_FACTORY_V2(hotaru, hotaru::Factory);
