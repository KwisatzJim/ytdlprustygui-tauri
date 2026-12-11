# Development roadmap

## Implemented since 0.2.2

- Apply the saved audio language to MP3 downloads, including each playlist item. Fall back to the usual best source when a matching track is unavailable.
- Keep MP3 conversion quality independent of source language selection.

## Next release verification

- Exercise the language picker in the packaged macOS and Linux apps using a multilingual video and a playlist with mixed language availability.
- Validate signed packaging and application launch on the supported macOS and Linux targets.
- Test manual format selection and queued cancellation with disposable media.
- Verify Windows process-tree cleanup before expanding platform support beyond macOS and Linux.
