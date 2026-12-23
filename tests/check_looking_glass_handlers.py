#!/usr/bin/env python3
"""パッチ適用済みの入力ハンドラーを、ゲストへ接続しない C スタブで検証する。"""

from pathlib import Path
import subprocess
import sys
import tempfile


def main():
    source_path, header_path = map(Path, sys.argv[1:])
    source = source_path.read_text()
    helpers = source[source.index("static int escapeChordPart("):source.index("bool app_isRunning(")]
    handlers = source[source.index("void app_handleKeyPress("):source.index("void app_handleKeyboardTyped(")]
    preamble = r'''
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <linux/input.h>
typedef struct { bool WantCaptureKeyboard; } TestIO;
typedef struct Keybind {
  int sc, charcode;
  void (*callback)(int, void *);
  void *opaque;
} *KeybindHandle;
static struct {
  int escapeKey;
  bool escapeShift, useSpiceInput, ignoreWindowsKeys;
} g_params;
static struct {
  bool escapeActive, escapeHelp, keyDown[KEY_MAX + 1];
  uint64_t escapeTime;
  int escapeAction;
  TestIO *io;
  KeybindHandle *bindings;
} g_state;
static struct { bool grab; } g_cursor;
static TestIO io;
static uint32_t linux_to_ps2[KEY_MAX + 1];
static int linux_to_imgui[KEY_MAX + 1];
static int events[64], eventCount, grabCount, fullscreenCount, errorCount;
static bool overlay;
static bool app_isOverlayMode(void) { return overlay; }
static bool core_inputEnabled(void) { return true; }
static uint64_t microtime(void) { return 1; }
static void core_setGrab(bool grab) { g_cursor.grab = grab; ++grabCount; }
static bool purespice_keyDown(uint32_t key) {
  assert(eventCount < 64); events[eventCount++] = (int)key; return true;
}
static bool purespice_keyUp(uint32_t key) {
  assert(eventCount < 64); events[eventCount++] = -(int)key; return true;
}
static void app_setOverlay(bool enabled) { overlay = enabled; }
static void ImGuiIO_AddKeyEvent(TestIO *unused, int key, bool down) {
  (void)unused; (void)key; (void)down;
}
static void fullscreen(int sc, void *opaque) {
  (void)sc; (void)opaque; ++fullscreenCount;
}
#define DEBUG_ERROR(...) (++errorCount)
#define ll_forEachNL(list, item, handle) \
  for (int item = 0; ((handle) = (list)[item]) != NULL; ++item)
static struct Keybind fullscreenBinding = { .charcode = 'F', .callback = fullscreen };
static KeybindHandle bindings[] = { &fullscreenBinding, NULL };
static LGEscapeChord escapeChord;
'''
    scenarios = r'''
static void reset(void) {
  memset(&g_state, 0, sizeof(g_state));
  memset(&g_params, 0, sizeof(g_params));
  g_params.escapeKey = KEY_LEFTCTRL;
  g_params.escapeShift = g_params.useSpiceInput = true;
  g_state.io = &io;
  g_state.bindings = bindings;
  io.WantCaptureKeyboard = overlay = g_cursor.grab = false;
  eventCount = grabCount = fullscreenCount = errorCount = 0;
  lgEscapeChordReset(&escapeChord);
  for (int key = 0; key <= KEY_MAX; ++key) linux_to_ps2[key] = key;
}
static void assertReleased(void) {
  assert(!g_state.escapeActive && !escapeChord.active && errorCount == 0);
  for (int key = 0; key <= KEY_MAX; ++key) assert(!g_state.keyDown[key]);
}
int main(void) {
  int count = 0;
  // Ctrl 単独・Ctrl+C・Ctrl+F がゲストへ届き、全画面操作にはならない。
  for (int shortcut = 0; shortcut < 3; ++shortcut) {
    reset();
    int key = shortcut == 1 ? KEY_C : KEY_F;
    int character = shortcut == 1 ? 'C' : 'F';
    app_handleKeyPress(KEY_LEFTCTRL, 0);
    if (shortcut) {
      app_handleKeyPress(key, character);
      app_handleKeyRelease(key, character);
    }
    app_handleKeyRelease(KEY_LEFTCTRL, 0);
    assert(eventCount == (shortcut ? 4 : 2));
    assert(events[0] == KEY_LEFTCTRL && events[eventCount - 1] == -KEY_LEFTCTRL);
    if (shortcut) assert(events[1] == key && events[2] == -key);
    assert(grabCount == 0 && fullscreenCount == 0);
    assertReleased(); ++count;
  }
  // 左右 Shift・押す順序・離す順序を変えても、取得切替と全画面を混同しない。
  for (int right = 0; right < 2; ++right)
    for (int shiftFirst = 0; shiftFirst < 2; ++shiftFirst)
      for (int releaseFirst = 0; releaseFirst < 2; ++releaseFirst)
        for (int action = 0; action < 2; ++action) {
          reset();
          int shift = right ? KEY_RIGHTSHIFT : KEY_LEFTSHIFT;
          int keys[] = { shiftFirst ? shift : KEY_LEFTCTRL,
                         shiftFirst ? KEY_LEFTCTRL : shift };
          app_handleKeyPress(keys[0], 0);
          app_handleKeyPress(keys[1], 0);
          assert(g_state.escapeActive && eventCount == 2);
          assert(events[0] == keys[0] && events[1] == -keys[0]);
          // 修飾キーの繰り返し押下は追加の操作として扱わない。
          app_handleKeyPress(keys[0], 0);
          app_handleKeyPress(keys[1], 0);
          if (action) {
            app_handleKeyPress(KEY_F, 'F');
            app_handleKeyRelease(KEY_F, 'F');
          } else {
            // 無関係なキーの解放だけでは取得を切り替えない。
            app_handleKeyRelease(KEY_C, 'C');
          }
          assert(grabCount == 0);
          app_handleKeyRelease(keys[releaseFirst], 0);
          assert(grabCount == 0);
          app_handleKeyRelease(keys[1 - releaseFirst], 0);
          assert(grabCount == !action && fullscreenCount == action && eventCount == 2);
          assertReleased(); ++count;
        }
  // 右 Ctrl は操作キーではない。
  reset();
  app_handleKeyPress(KEY_RIGHTCTRL, 0);
  app_handleKeyPress(KEY_LEFTSHIFT, 0);
  app_handleKeyRelease(KEY_LEFTSHIFT, 0);
  app_handleKeyRelease(KEY_RIGHTCTRL, 0);
  assert(eventCount == 4 && grabCount == 0);
  assertReleased(); ++count;
  // Shift 併用をオフにすれば、従来の単独キー操作を維持する。
  reset(); g_params.escapeShift = false;
  app_handleKeyPress(KEY_LEFTCTRL, 0);
  app_handleKeyRelease(KEY_LEFTCTRL, 0);
  assert(eventCount == 0 && grabCount == 1);
  assertReleased(); ++count;
  printf("入力ハンドラー: %d シナリオ成功\n", count);
  return 0;
}
'''
    with tempfile.TemporaryDirectory() as directory:
        harness = Path(directory) / "input.c"
        harness.write_text(f'#include "{header_path.name}"\n' + preamble + helpers + handlers + scenarios)
        executable = Path(directory) / "input-check"
        subprocess.run(["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", "-Wno-unused-parameter",
                        "-I", str(header_path.resolve().parent), str(harness), "-o", str(executable)], check=True)
        subprocess.run([str(executable)], check=True)


if __name__ == "__main__":
    main()
