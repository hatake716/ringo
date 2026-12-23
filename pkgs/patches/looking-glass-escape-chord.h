#ifndef LOOKING_GLASS_ESCAPE_CHORD_H
#define LOOKING_GLASS_ESCAPE_CHORD_H

#include <stdbool.h>

enum LGEscapeChordPart
{
  LG_ESCAPE_OTHER = -1,
  LG_ESCAPE_PRIMARY,
  LG_ESCAPE_LEFT_SHIFT,
  LG_ESCAPE_RIGHT_SHIFT
};

enum LGEscapeChordEvent
{
  LG_ESCAPE_CHORD_NONE     = 0,
  LG_ESCAPE_CHORD_BEGIN    = 1,
  LG_ESCAPE_CHORD_END      = 2,
  LG_ESCAPE_CHORD_RESERVED = 4
};

typedef struct
{
  bool held[3];
  bool active;
} LGEscapeChord;

static inline void lgEscapeChordReset(LGEscapeChord * state)
{
  *state = (LGEscapeChord) { 0 };
}

static inline unsigned int lgEscapeChordUpdate(
    LGEscapeChord * state, int part, bool down)
{
  if (part < LG_ESCAPE_PRIMARY || part > LG_ESCAPE_RIGHT_SHIFT)
    return LG_ESCAPE_CHORD_NONE;

  state->held[part] = down;
  if (!state->active)
  {
    if (!down || !state->held[LG_ESCAPE_PRIMARY] ||
        !(state->held[LG_ESCAPE_LEFT_SHIFT] || state->held[LG_ESCAPE_RIGHT_SHIFT]))
      return LG_ESCAPE_CHORD_NONE;

    state->active = true;
    return LG_ESCAPE_CHORD_BEGIN | LG_ESCAPE_CHORD_RESERVED;
  }

  // 両修飾キーが解放されるまでは、繰り返し押下でも再発火させない。
  if (!state->held[LG_ESCAPE_PRIMARY] && !state->held[LG_ESCAPE_LEFT_SHIFT] &&
      !state->held[LG_ESCAPE_RIGHT_SHIFT])
  {
    state->active = false;
    return LG_ESCAPE_CHORD_END | LG_ESCAPE_CHORD_RESERVED;
  }
  return LG_ESCAPE_CHORD_RESERVED;
}

#endif
