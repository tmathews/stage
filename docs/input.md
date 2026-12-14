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

## Players

A player is not a device. It says which devices a position at the game reads,
and holds that position's bindings.

| A Player Has | Meaning |
| --- | --- |
| Keyboard | Whether its actions read the keyboard |
| Mouse | Whether its actions read the mouse's buttons |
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

## Profiles

Bindings save to text and load from it, a line per binding:

```text
deadzone 0.2
threshold 0.5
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
| `<action> key <Key>` | A key, named by its position |
| `<action> pad <Button>` | A pad button, named by its position |
| `<action> mouse <Button>` | A mouse button |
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
