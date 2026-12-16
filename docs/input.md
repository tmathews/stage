# Input

An app asks about actions, such as jump or move, and never about keys or
buttons. Who is asking matters: each player reads their own devices through
their own bindings.

| Term | Meaning |
| --- | --- |
| Action | Something the app asks about, which it names itself |
| Source | A key, a pad or mouse button, or an axis pushed one way |
| Binding | One action paired with one source or stick |
| Player | A position at the game: its devices and its bindings |
| Profile | A player's bindings saved as text |
| Slot | A pad's place, 0 to 3 (see [Gamepads](gamepads.md)) |
| Pointer | Anything with a position: a mouse, a finger, a pad's cursor |
| Origin | Where a pointer comes from, which is also its identity |
| Primary | The one pointer a menu follows |

## Players

A player is not a device. It says which devices a position at the game reads,
and holds that position's bindings.

| A Player Has | Meaning |
| --- | --- |
| Keyboard | Whether its actions read the keyboard |
| Pointer | No mouse or finger, all of them, or one mouse |
| Pad | No pad, every pad, or the pad in one slot |
| Bindings | What its actions are bound to |

An app starts with one player that reads every device, so a single-player
game needs no setup. A local multiplayer game adds a player per pad. Asking
about a player that does not exist reads as nothing held.

The app decides which player reads which slot. Stage never assigns one,
because only the app knows whether a pad joining means a new player.

## Bindings

Every player starts with a copy of the config's default bindings. From then
on a player's bindings are their own: rebinding an action for player two
leaves player one as they were.

Each player owns their bindings because layouts are personal. Two people on
the same couch want different buttons, and one may need a control scheme the
other could not use.

How far a stick must move before it counts, and how far a trigger must travel
to press, are part of the bindings for the same reason. A player who needs a
larger deadzone or a lighter trigger sets it without changing anyone else's.

## Pointers

A mouse, a finger on a touch screen and a gamepad's own cursor all point, so
Stage treats all three as pointers. What tells them apart is where each
comes from:

| Origin | Is | Lasts |
| --- | --- | --- |
| Mouse, by number | A mouse on the desk; number 0 is the desktop's own | Always, for number 0 |
| Touch, by finger | A finger on a touch screen | While it touches |
| Pad, by slot and side | The cursor from a sensor on half a gamepad | While the pad is connected |

A finger holds the left button while it touches, so code written for a
click works for a tap.

A desktop sums every mouse into its one pointer, so there is one mouse
unless the compositor tells them apart. Where it does, the first mouse stays
the desktop's pointer and each further one gets a number. A further mouse
says only how far it moved, so Stage keeps its place and the app draws its
cursor, as for a pad's cursor.

The compositor numbers mice from 1, as it does gamepads, because that is
the number shown to the person holding one. Stage counts from 0 like its pad
slots and players, so a mouse's number here is the compositor's less one.

> [!NOTE]
> No compositor tells its mice apart yet. Scripts can play further mice, to
> build a game against.

A mouse that leaves the window keeps the place it left from, and says it is
no longer over the window. What an app lights up or keeps open under a
pointer checks that, or a mouse that left across a button holds it lit.

### The Primary Pointer

One pointer is the primary: the mouse or finger that pressed last. An app
that asks for "the pointer" gets that one, which is why menus and tools work
by touch with nothing written for it.

A second finger does not take over while the first still holds, so a drag is
never stolen. When the primary finger lifts, the desktop's mouse leads again.

A pad's cursor is never the primary. A game reads it on purpose, and it must
not move a menu that someone else is using with a mouse.

### Whose Pointer It Is

Nothing stores an owner. A pointer belongs to whichever player reads where
it comes from:

| Pointer | Belongs To |
| --- | --- |
| A mouse or finger | Players whose pointer choice covers it |
| A pad's cursor | The player who reads that pad's slot |

A pad that changes hands therefore takes its cursors with it. A pad held as
two halves has a cursor on each, and both belong to the same player, told
apart by side.

### Pad Cursors

A pad's cursor reports only how far it moved. Stage keeps its position, holds
it inside the app's space, and starts it at the centre. The app draws it,
since only the app knows what each player's cursor looks like, and may place
it, such as at the start of a turn.

Pad cursors are off until the app asks for them, like motion sensors,
because a sensor that is always on costs battery. A pad cursor has no
buttons of its own: the pad's buttons are bound as actions like any other.

How fast a cursor moves is part of its player's bindings, so it saves with
their profile.

## Profiles

Bindings save to text and load from it, a line per binding:

```text
deadzone 0.2
threshold 0.5
cursor_speed 1
jump key Space
jump pad South
fire axis+ RightTrigger
move stick Left
move keys A D W S
```

A profile is that text, kept wherever the app keeps its saves. Swapping a
player's profile replaces their bindings, and can happen at any time.

| Line | Binds |
| --- | --- |
| `deadzone <0 to 1>` | How far a stick moves before it counts |
| `threshold <0 to 1>` | How far an axis bound as a button moves to press |
| `cursor_speed <0.05 to 20>` | How far a pad's cursor moves: 2 is twice as far |
| `<action> key <Key>` | A key, named by its position |
| `<action> pad <Button>` | A pad button, named by its position |
| `<action> mouse <Button>` | A button on the player's mice, or `Left` for a touch |
| `<action> axis+ <Axis>` | An axis pushed right, down or in |
| `<action> axis- <Axis>` | An axis pushed left or up |
| `<action> stick <Left, Right or Dpad>` | A pad stick, as a 2D action |
| `<action> keys <L> <R> <U> <D>` | Four keys, as a 2D action |

Blank lines and lines starting with `#` are skipped. A line that cannot be
read is an error naming its line number, so a hand-edited profile fails
loudly instead of losing a binding.

> [!NOTE]
> Keys and buttons are named by where they sit, not by what is printed on
> them. A profile made on one keyboard layout or pad brand means the same
> physical controls on another.
