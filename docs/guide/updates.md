# Shadowroom 0.2.11

**Scan JPEGs faster.** If you import pictures that lost their camera details during editing or sharing, Shadowroom spends less time looking for that information. This also helps with RAW+JPEG pairs. The improvement is automatic.

**New to Import?** Press **F1** and choose **Open User Guide** to learn how to import from a folder, check for duplicates and choose what to copy.

## Shadowroom 0.2.10

**Check a card before copying it.** In Import, choose **Deep Check** to compare every photo with earlier imports and the local catalog. It works across different folders and filenames. Review the matches before unchecking them. Nothing is deleted, and a normal scan stays quick.

**See what's behind a thumbnail.** Catalog shows JPEG, RAW, RAW+JPEG and other formats on the pictures. For new copies, head to the Import tab. Use Ctrl+O to work in an existing folder.

**Decide which cards to offer.** Open Preferences → Import → Card handling. Drives controls automatic discovery. A scanned card has its own Offer or Ignore choice, saved separately for each card.

**Practice without changing your photos.** Press F1 and choose Open User Guide. Try P, X and the number keys on six sample photos. Search the guide with Ctrl+F or click an illustration to enlarge it. The guide works offline.

**Reopen these notes.** Press Ctrl+K and search for What's New. On a Mac, use Command instead of Ctrl.

## Shadowroom 0.2.9

**Preview a movie before importing.** Filter Import to Videos and double-click a clip. On Linux, supported videos show a still even when the camera didn't make a thumbnail. Press P or choose Open in Player to watch the original. This also works on macOS.

**Missing a preview on Fedora?** If optional packages were disabled when you installed Shadowroom, install FFmpeg. Some camera codecs still need a separate player.

```sh
sudo dnf install /usr/bin/ffmpeg
```

## Shadowroom 0.2.8

**Clean up one folder.** Select it in Catalog, then scan for duplicates. Review each exact set and use Trash Duplicate Copies to keep a copy from each group. Check the count and Trash destination before confirming. Photos that look alike but have different bytes are separate.

**Moved a previous import?** If you moved a copy within your library and kept its filename, Import can verify it and keep it out of New. Use Deep Check for renamed files.

## Shadowroom 0.2.7

**Start reviewing sooner.** Larger folders open faster. You can browse the first photos while the rest of a card is still being scanned. Fedora uses accelerated JPEG previews where supported. Export still copies your originals.
