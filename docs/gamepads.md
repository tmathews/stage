# Gamepads

Stage presents every gamepad the same way, whatever reads it: buttons named
by where they sit, sticks and triggers as fractions, and motion in SI units.
Up to four pads are tracked at once, each keeping its slot while connected.

| Term | Meaning |
| --- | --- |
| Slot | A pad's place, 0 to 3, which players choose pads by |
| evdev | Linux's event devices, which the kernel's pad drivers report through |
| Mapping | A line naming a pad model's numbered buttons and axes |
| GUID | A pad model's identity: its bus, maker, product, version and name |
| Gyroscope | The sensor that measures how fast the pad turns |
| Accelerometer | The sensor that measures the force on the pad, gravity included |

## Where Pads Come From

On Linux, Stage reads pads from one of two places. The window decides when
it opens:

| Source | Used When |
| --- | --- |
| The compositor | It offers the experimental gamepad protocol |
| The devices | Otherwise, and on any compositor without the protocol |

```sh
cargo run --example pads -- --pads devices
```

That reads the devices even where the compositor offers pads, to test the
path other desktops take. A compositor that hides the real pads from apps
leaves only its virtual copies to read, which carry no motion; turn its
hiding off first to read the pads themselves.

A compositor that offers the protocol reads the pads itself and hands them
to the window the player is driving. A press meant for the desktop's own
interface then never reaches the game. Such a compositor gives other apps
a virtual copy of each pad, so Stage reads only one source, never both, or
each pad would appear twice.

Through the compositor, a pad differs in three ways:

| Difference | Why |
| --- | --- |
| The Guide button never arrives | The compositor keeps Home for itself |
| Input arrives only while the window holds the pads | Leaving lets go of everything held |
| A pad's slot is its player number, less one | So every app agrees who player one is |

## Buttons

The face buttons are named by position (south is the bottom one), because
that's what stays the same across makers. The pad's family says what's
printed on them, for prompts.

Beyond a standard pad's buttons, Stage names the extras some pads have:

| Button | Is |
| --- | --- |
| Misc | Share on an Xbox Series pad, Capture on a Nintendo one |
| Paddle 1 to 4 | Back paddles: upper right, upper left, lower right, lower left |
| Touchpad | Pressing the touchpad in |
| Left and right extra | Buttons on the top edge beside the shoulders (L4, R4) |

The paddles follow SDL's order, so a game's paddle bindings mean the same
pad buttons in both.

## Mappings

A pad on Linux's generic driver reports numbered buttons in whatever order
its maker chose, so its bottom button may come first or second. A mapping
names them for one pad model. Stage reads SDL's mapping format, which keeps
a mapping written for SDL working here unchanged:

```text
03000000c82d00000660000011010000,8BitDo Pro 2,a:b1,b:b0,x:b4,y:b3,leftx:a0,dpup:h0.1,
```

That line says the 8BitDo Pro 2's second button (`b1`) is the bottom one,
its first (`b0`) the right one, and so on.

Stage carries SDL's own mappings for Linux. An app adds more by passing
their text to `stage::input::add_mappings`, such as a copy of the
community's `gamecontrollerdb.txt` read from the app's files. Added
mappings replace Stage's for the same pad and apply to pads connected
after.

> [!NOTE]
> Stage's own mappings apply only to pads on the generic driver. A
> dedicated driver (for Sony, Nintendo and Xbox pads) already names its
> buttons, and its version numbers don't match SDL's list. An app's
> mappings apply to every pad.

A pad with no mapping is read by rules that fit the kernel's drivers. The
rules cover which codes are north and west, which axes are the right stick,
and how the d-pad arrives. Pads are matched as SDL matches them: the exact
version and name first, then either one relaxed.

## Motion

Pads with a gyroscope and accelerometer report them once the app asks with
`Engine::motion`. They stay off until then, since they report hundreds of
times a second. A pad says whether it has them.

| Reading | Unit | Holds |
| --- | --- | --- |
| Accelerometer | m/s² | The last reading. At rest face up, y reads about +9.8 |
| Gyroscope | Radians a second | The last reading |
| Turned | Radians | How far the pad turned since the previous tick |

The axes are the pad's own, held as played: x to the player's right, y up
through the face, z towards the player. These are SDL's axes too.

> [!TIP]
> For aiming, read how far the pad turned. A pad reports 200 or more times
> a second, so the last reading alone misses most of the turn.

### Drift Correction

Every gyroscope reads a little off zero at rest, and the error shifts as
the pad warms. Summed into an aim, it becomes a slow creep, so Stage
measures it and takes it out of the readings.

A measurement is a second of the pad at rest: the gyroscope steady and
slower than any real error (5°/s), and gravity not moving across the
accelerometer. The first measurement is used at once. Later ones blend in
over a few seconds, so the correction follows the error without jumping.

| Control | Effect |
| --- | --- |
| `Engine::calibrate` | The next measurement replaces the error, for a calibrate option |
| `Engine::correct_gyro` | Turns the correction off or on, for apps that want raw readings |

A pad shows whether it's at rest and measuring, for a "set the pad down"
prompt, and keeps its uncorrected reading beside the corrected one.

> [!NOTE]
> Pads a script connects start with correction off. Scripted readings
> repeat exactly, so a scripted steady turn would be measured as error.

A steady turn slower than 5°/s on a flat table can't be told from rest, and
is measured as error. Recentring an aim stays the app's own work, since
only the app knows where its centre is.

Through the devices, the kernel gives motion only for pads its driver
knows, such as Sony's and Nintendo's, as a second device beside the pad.
Nintendo's driver keeps the pad's own axis directions, which Stage turns to
match. Through the compositor, motion comes for whatever pads it reads.

## Touchpads and Cursors

Some pads carry a touchpad, and some a sensor that lets half the pad slide
over a table like a mouse. Both belong to the pad, so they arrive with it
and follow whoever reads it.

| Part | Reports | Where It Is Read |
| --- | --- | --- |
| Touchpad | Each finger's place, 0 to 1 across it, up to two | The pad's state |
| Cursor | A pointer per half of the pad | The pointers (see [Input](input.md)) |

A touchpad reports whenever a finger is on it. Cursors stay off until the
app asks for them, since the sensor costs the pad's battery.

Where each comes from depends on who reads the pad:

| Source | Touchpad | Cursor |
| --- | --- | --- |
| The compositor | Yes | Yes, from version 2 of its protocol |
| The devices | Yes, from the node beside the pad's | No |

Pressing the touchpad in is a button like any other, and is not a touch.

## Known Limits

| Limit | Workaround |
| --- | --- |
| Pads on the generic driver have no motion | None through the devices; a compositor that reads the pad may provide it |
| Through the devices, Steam's virtual pad appears beside the real one | Close Steam, or play through a compositor that provides the pads |
| Rumble, motion and the extra buttons are checked by tests, not yet on every pad | Report a pad that reads wrong, with its mapping line |
| Touchpads and cursors are checked by tests and scripts, not yet on a real pad | Report a pad whose touches or cursor read wrong |
| No compositor sends pad cursors yet | Scripts can play them, to build a game against |
| Through the devices, the desktop also moves its own pointer with a pad's touchpad | Play through a compositor that provides the pads |
