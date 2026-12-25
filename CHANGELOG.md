# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). There is no numbered release yet.

## Unreleased

### Added
- Floating orb that shows which senses are on, with a quick-actions menu
- Five senses: microphone, system audio, screen, camera and files
- Speech recognition on the PC, with three models and automatic switching in noisy rooms
- Ask window with streamed answers, follow-up suggestions, a Stop button and a visible list of what will be sent
- Hold-to-talk questions
- Chat history and memory across sessions, stored locally
- Speaker names from Microsoft Teams (experimental)
- Source hints and auto mode
- Monthly budget and cost per answer
- Block list for apps that must never be read
- Settings for shortcuts, look, fonts, speech, memory and diagnostics

### Changed
- Windows need about 60% less memory, and speech models 20 to 35% less
- Speech recognition uses about half the CPU time
- Locking the PC or putting it to sleep now stops every sense

### Fixed
- Audio could keep being captured after a sense was switched off and on quickly
- Pausing and resuming could turn on senses that were not on before
- A failed summary could lose a meeting's transcript
- A question could wait forever for a camera that did not start
- Starting Adsum twice no longer adds a second orb
