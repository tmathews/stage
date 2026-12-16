# Sound

Stage plays sound effects and music through a mixer that runs on the audio
device's own thread. An app asks for sounds from its frame loop, and nothing
it asks ever waits on the device.

```sh
cargo run --example showcase3d
```

That plays a hum from the bouncing ball. Orbiting the camera moves it from
one ear to the other.

| Term | Meaning |
| --- | --- |
| Voice | One sound playing; up to 64 at once |
| Bus | A group of voices sharing a volume: master, music, effects, voice |
| Ramp | A change spread over a moment, so it does not click |
| Listener | Whoever hears the world's sounds, usually the camera |
| Emitter | A sound's place in the world |
| Stream | Samples the app makes itself and feeds as it goes |

## Playing

A sound is played by name. Its file is read and decoded on a thread of its
own the first time, then kept, so a large file never stalls a frame. A sound
asked for before it has decoded starts once it has.

Every voice plays through a bus: its own volume, then the bus's, then the
master's. Music streams from its file and crossfades to the next track.

## Changing a Playing Sound

A playing sound's volume, balance and speed can each be moved, at once or
over a time. Speed is also pitch: twice as fast is an octave up.

Every change is a ramp, even one asked for at once, which takes a hundredth
of a second. A gain that jumped would be heard as a click.

## Sounds With a Place

A sound can be given a place in the world instead of a balance. The app says
where the listener is, usually from its camera each frame, and each placed
sound is then heard from there:

| What Changes | With |
| --- | --- |
| Which ear | The side of the listener the sound is on |
| How loud | Its distance: full within its near distance, silent by its far one |
| Its pitch | How fast the sound and the listener close on each other |

A moved sound glides to its new place over about two ticks, so a sound that
moves every frame never steps.

The pitch shift assumes a world measured in metres. A world in other units
sets its own speed of sound, and zero turns the shift off.

> [!NOTE]
> Placing is arithmetic done before the mixer: it works out two gains and a
> speed, and the mixer plays them. That keeps the real-time thread simple,
> and it is why a placed sound is still plain stereo. There is no sense of
> height, or of front against back.

## Sounds the App Makes

Not every sound comes from a file. An app can make its own in two ways:

| Way | For | How It Plays |
| --- | --- | --- |
| A sound from samples | A short generated effect, made once | By name, like a file's |
| A stream | Sound made as it goes: a synthesiser, a voice from the network, a video | Whatever is written to it, on its bus |

A stream plays what it has been given and is silent while it has nothing,
so a slow writer drops out without stalling the rest of the mix. Up to eight
streams play at once.

The app names the rate and channel count it writes at, and the stream
converts to the output's. That is done as the samples are written, before
they reach the mixer, so the real-time thread only plays what is ready.

| When | A Stream |
| --- | --- |
| The output device has not opened yet | Has no room, so the app holds or drops what it has, as when full |
| Sound is turned off | Takes samples at the pace they would have played, and plays nothing |

A silent stream keeps that pace so an app that times itself by its sound,
such as a video player, behaves the same with sound off.

### Keeping Time by a Stream

A stream reports how many seconds of what was written have played, and how
many are still waiting. A video player shows the picture that belongs to
the played time, since sound that drifts is heard and a picture a few
milliseconds off is not seen.

| When | The Played Time |
| --- | --- |
| The stream has nothing left to play | Stops at what was written |
| The stream is held | Stops, and carries on after |
| Sound is paused, or the window is hidden | Stops, and carries on after |
| Sound is turned off | Follows the app's clock, so a headless run steps it a frame at a time |

An app holds one stream through its writer, without pausing the bus it
plays on: a paused video leaves the game's music running. A held stream
fades out over a moment, keeps what it was given, and still takes more
until it is full. A silent stream holds its clock the same way.

The played time counts what has left the stream for the output device. The
device's own delay, a few milliseconds, is not included.

## A Second Mix

An app can run a mixer with no device and collect its output itself. That is
how a view streamed to another machine gets sound of its own, apart from
what plays locally, and how tests check the mixer.

## Known Limits

| Limit | Workaround |
| --- | --- |
| A placed sound is stereo: no height, no front against back | Lower the volume of what is behind, if it matters |
| One listener | For split screen, place each sound for the nearest player |
| No effects on a bus, such as reverb or a filter | Bake the effect into the sound |
| A play beyond 64 voices is dropped | Stop sounds that no longer matter |
| When the output device goes away, sound stops until restart | Restart the app |
