cosmic-files = COSMIC Files
comment = File manager for the COSMIC desktop
keywords = Folder;Manager;
empty-folder = Empty folder
empty-folder-hidden = Empty folder (has hidden items)
no-results = No results found
filesystem = Filesystem
home = Home
networks = Networks
notification-in-progress = File operations are in progress
trash = Trash
recents = Recents
undo = Undo
today = Today

# Filename search
search-input = Search filenames
save-search = Save search
run-saved-search = Run saved search
edit-saved-search = Edit saved search
remove-saved-search = Remove saved search
saved-search-folder = Folder path
saved-search-unreadable = Unreadable saved search
saved-search-update-failed = Could not update the saved search.
saved-search-folder-unavailable = The folder for “{ $name }” is unavailable. Edit the saved search to choose a folder.
search-by-name-in = Filename search in { $location }
search-folder-and-subfolders = Folder and subfolders
search-current-folder-only = Current folder only
search-options = Search options
file-pane = Files in { $title }
saved-search-collision-label = { $number }. { $label }
search-traversal-limit = Search stays on this filesystem and skips folder symlinks.
search-excluded-mounts =
    { $count ->
        [one] Skipped one nested mount.
       *[other] Skipped { $count } nested mounts.
    }
search-relevance = Relevance
search-name-order = Name (A–Z)
search-modified-order = Modified (newest first)
search-any-kind = Any kind
search-folder-kind = Folder
search-any-date = Any modification date
search-last-24-hours = Last 24 hours
search-last-7-days = Last 7 days
search-last-30-days = Last 30 days
search-enter-filename = Enter a filename or part of a filename.
search-running-announcement = Searching filenames
search-running = Searching… { $shown } shown, { $matched } found so far.
search-complete = Showing { $shown } of { $matched } matches.
search-partial = Some entries could not be searched. Showing { $shown } of at least { $matched } matches.
search-stopped = Search stopped. { $shown } shown, { $matched } found before stopping.
search-inaccessible = You don’t have permission to search this location.
search-unavailable = This search location is unavailable.
search-stop = Stop
search-more = More matches
search-page = Page { $page }
search-close = Close search
search-unsupported = Filename search is unavailable for this location.
search-index-rebuilding = Direct scan · Preparing the experimental local filename index
search-index-built = Direct scan · Local filename index prepared
search-index-provenance = Local filename index · { $entries } entries · Snapshot rebuilt { $age } s ago
search-index-degraded = Local filename index unavailable · Used direct scan
search-direct-retry = Search directly

# Current-folder filter
folder-filter = Filter
folder-filter-input = Filter this folder
folder-filter-empty = No matching items in this folder.

# Desktop view options
desktop-view-options = Desktop view options...
show-on-desktop = Show on Desktop
desktop-folder-content = Desktop folder content
mounted-drives = Mounted drives
trash-folder-icon = Trash folder icon
icon-size-and-spacing = Icon size and spacing
icon-size = Icon size
grid-spacing = Grid spacing

# List view
list-density = List density
list-density-comfortable = Comfortable
list-density-compact = Compact
search-parent-root = Current folder
sort-column-ascending = { $column }, ascending
sort-column-descending = { $column }, descending
name = Name
modified = Modified
trashed-on = Trashed
size = Size

# Progress footer
details = Details
dismiss = Dismiss message
operations-running = {$running} {$running ->
    [one] operation
    *[other] operations
  } running ({$percent}%)...
operations-running-finished = {$running} {$running ->
    [one] operation
    *[other] operations
  } running ({$percent}%), {$finished} finished...
pause = Pause
resume = Resume
operation-announcement-cancelled = File operation canceled
operation-announcement-failed = File operation failed
operation-announcement-finished = File operation finished
operation-announcement-batch = File operations finished. { $completed } completed, { $failed } failed, { $cancelled } canceled.

# Dialogs

## Compress Dialog
create-archive = Create archive

## Copy To Dialog
copy-to-title = Select copy destination
copy-to-button-label = Copy

## Extract Dialog
extract-password-required = Password required
extract-to = Extract To...
extract-to-title = Extract to folder

## Empty Trash Dialog
empty-trash = Empty trash
empty-trash-title = Empty trash?
empty-trash-warning = Items in the Trash folder will be permanently deleted

## Mount Error Dialog
mount-error = Unable to access drive

## Move To Dialog
move-to-title = Select move destination
move-to-button-label = Move

## New File/Folder Dialog
create-new-file = Create new file
create-new-folder = Create new folder
file-name = File name
folder-name = Folder name
file-already-exists = A file with that name already exists
folder-already-exists = A folder with that name already exists
name-hidden = Names starting with "." will be hidden
name-invalid = Name cannot be "{$filename}"
name-no-slashes = Name cannot contain slashes

## Open/Save Dialog
cancel = Cancel
create = Create
open = Open
open-file = Open file
open-folder = Open folder
open-in-new-tab = Open in new tab
open-in-new-window = Open in new window
open-item-location = Reveal in Parent
open-multiple-files = Open multiple files
open-multiple-folders = Open multiple folders
save = Save
save-file = Save file

## Open With Dialog
open-with-title = How do you want to open "{$name}"?
browse-store = Browse {$store}
other-apps = Other applications
related-apps = Related applications
context-action = Context action
context-action-confirm-title = Run "{$name}"?
context-action-confirm-warning = This will run on {$items} {$items ->
    [one] item
    *[other] items
  }.
run = Run

## Permanently delete Dialog
selected-items = The {$items} selected items
permanently-delete-question = Permanently delete?
delete = Delete
permanently-delete-warning = {$target} will be permanently deleted. This action can't be undone.

## Rename Dialog
rename-file = Rename file
rename-folder = Rename folder
rename-confirm = Rename

## Change Sidebar Label Dialog
sidebar-label = Sidebar label

## Replace Dialog
replace = Replace
replace-title = "{$filename}" already exists in this location
replace-warning = Do you want to replace it with the one you are saving? Replacing it will overwrite its content.
replace-warning-operation = Do you want to replace it? Replacing it will overwrite its content.
replace-warning-same-operation = This operation already placed an item here. Choose Skip or Keep Both to preserve it.
original-file = Original file
replace-with = Replace with
apply-to-all = Apply to all
apply-conflict-choice-to-remaining = Apply Replace or Skip to remaining conflicts in this transfer
keep-both = Keep both
skip = Skip

## Set as Executable and Launch Dialog
set-executable-and-launch = Set as executable and launch
set-executable-and-launch-description = Do you want to set "{$name}" as executable and launch it?
set-and-launch = Set and launch

## Metadata Dialog
open-with = Open with
owner = Owner
group = Group
other = Other
mixed = Mixed
### Mode 0
none = None
### Mode 1 (unusual)
execute-only = Execute-only
### Mode 2 (unusual)
write-only = Write-only
### Mode 3 (unusual)
write-execute = Write and execute
### Mode 4
read-only = Read-only
### Mode 5
read-execute = Read and execute
### Mode 6
read-write = Read and write
### Mode 7
read-write-execute = Read, write, and execute

## Favorite Path Error Dialog
favorite-path-error = Error opening directory
favorite-path-error-description =
    Unable to open "{$path}"
    "{$path}" might not exist or you might not have permission to open it

    Would you like to remove it from the sidebar?
remove = Remove
keep = Keep
file-pin-unavailable = Pinned file unavailable
file-pin-unavailable-description =
    The file at “{$path}” could not be verified. Choose the file again to update this pin.
file-pin-choose = Choose File
file-pin-reselect = Choose File for Pin…

# Context Pages

## About
repository = Repository
support = Support

## Add Network Drive
add-network-drive = Add network drive
connect = Connect
connect-anonymously = Connect anonymously
connecting = Connecting...
domain = Domain
enter-server-address = Enter server address
network-drive-description =
    Server addresses include a protocol prefix and address.
    Examples: ssh://192.168.0.1, ftp://[2001:db8::1]
### Make sure to keep the comma which separates the columns
network-drive-schemes =
    Available protocols,Prefix
    AppleTalk,afp://
    File Transfer Protocol,ftp:// or ftps://
    Network File System,nfs://
    Server Message Block,smb://
    SSH File Transfer Protocol,sftp:// or ssh://
    WebDAV,dav:// or davs://
network-drive-error = Unable to access network drive
password = Password
remember-password = Remember password
try-again = Try again
username = Username

## Operations
cancelled = Cancelled
edit-history = Edit history
history = History...
no-history = No items in history.
pending = Pending
progress = {$percent}%
progress-cancelled = {$percent}%, cancelled
progress-failed = {$percent}%, failed
progress-paused = {$percent}%, paused
failed = Failed
complete = Complete
compressing = Compressing {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}" ({$progress})...
compressed = Compressed {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}"
copy_noun = Copy
pasted-image = Pasted Image
pasted-text = Pasted Text
pasted-video = Pasted Video
creating = Creating "{$name}" in "{$parent}"
created = Created "{$name}" in "{$parent}"
copying = Copying {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}" ({$progress})...
copied = Copied {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}"
deleting = Deleting {$items} {$items ->
        [one] item
        *[other] items
    } from {trash} ({$progress})...
deleted = Deleted {$items} {$items ->
        [one] item
        *[other] items
    } from {trash}
emptying-trash = Emptying {trash} ({$progress})...
emptied-trash = Emptied {trash}
extracting = Extracting {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}" ({$progress})...
extracted = Extracted {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}"
setting-executable-and-launching = Setting "{$name}" as executable and launching
set-executable-and-launched = Set "{$name}" as executable and launched
setting-permissions = Setting permissions for "{$name}" to {$mode}
set-permissions = Set permissions for "{$name}" to {$mode}
moving = Moving {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}" ({$progress})...
moved = Moved {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}"
permanently-deleting = Permanently deleting {$items} {$items ->
        [one] item
        *[other] items
    }
permanently-deleted = Permanently deleted {$items} {$items ->
        [one] item
        *[other] items
    }
removing-from-recents = Removing {$items} {$items ->
        [one] item
        *[other] items
    } from {recents}
removed-from-recents = Removed {$items} {$items ->
        [one] item
        *[other] items
    } from {recents}
renaming = Renaming "{$from}" to "{$to}"
renamed = Renamed "{$from}" to "{$to}"
restoring = Restoring {$items} {$items ->
        [one] item
        *[other] items
    } from {trash} ({$progress})...
restored = Restored {$items} {$items ->
        [one] item
        *[other] items
    } from {trash}
unknown-folder = unknown folder

## Open with
menu-open-with = Open with...
default-app = {$name} (default)
search-application = Search by app name

## Show details
show-details = Show details...
type = Type: {$mime}
items = Items: {$items}
item-size = Size: {$size}
item-created = Created: {$created}
item-modified = Modified: {$modified}
item-accessed = Accessed: {$accessed}
calculating = Calculating...
checksum = {$kind} checksum
calculate = Calculate
error = Error

## Settings
settings = Settings
single-click = Single click to open
show-recents = Recents folder in the sidebar

### Appearance
appearance = Appearance
theme = Theme
match-desktop = Match desktop
dark = Dark
light = Light

### Type to search
type-to-search = Type to search
type-to-search-recursive = Searches the current folder and all subfolders
type-to-search-enter-path = Enters the path to the directory or file
type-to-search-select = Selects the first matching file or folder

# Context menu
add-to-sidebar = Add to sidebar
pin-item = Pin item
pin-item-location = Pin item location
pin-item-locations = Pin item locations
pin-containing-folder = Pin containing folder
pin-folder = Pin folder
clear-recents-history = Clear Recents history
compress = Compress...
copy-to = Copy to...
delete-permanently = Delete permanently
eject = Eject
extract-here = Extract
new-file = New file...
new-folder = New folder...
open-in-terminal = Open in terminal
move-to = Move to...
move-to-trash = Move to trash
restore-from-trash = Restore from trash
remove-from-sidebar = Remove from sidebar
change-sidebar-label = Change sidebar label
sort-by-name = Sort by name
sort-by-modified = Sort by modified
sort-by-size = Sort by size
sort-by-trashed = Sort by delete time
remove-from-recents = Remove from recents

## Desktop
change-wallpaper = Change wallpaper...
desktop-appearance = Desktop appearance...
display-settings = Display settings...

# Menu

## File
file = File
new-tab = New tab
new-window = New window
reload-folder = Reload folder
rename = Rename...
close-tab = Close tab
reopen-closed-tab = Reopen closed tab
tab-location-unavailable = Could not open “{ $location }”.
restore-workspace = Restore saved tabs
clear-workspace = Clear saved tabs
workspace-restore-on-launch = Restore saved tabs when launching Files
workspace-none-saved = No saved tabs are available.
workspace-cleared = Saved tabs cleared.
workspace-clear-failed = Could not clear saved tabs.
split-view = Split view
close-split-view = Close split view
left-pane = Left pane
right-pane = Right pane
swap-panes = Swap panes
copy-to-other-pane = Copy to other pane
move-to-other-pane = Move to other pane
search-result-accessible-label = { $name }, in { $folder }
quit = Quit

## Edit
edit = Edit
cut = Cut
copy = Copy
copy-path = Copy path
paste = Paste
select-all = Select all

## View
zoom-in = Zoom in
default-size = Default size
zoom-out = Zoom out
view = View
grid-view = Grid view
list-view = List view
show-hidden-files = Show hidden files
list-directories-first = List directories first
gallery-preview = Gallery preview
menu-settings = Settings...
menu-about = About COSMIC Files...

## Sort
sort = Sort
sort-a-z = A-Z
sort-z-a = Z-A
sort-newest-first = Newest first
sort-oldest-first = Oldest first
sort-smallest-to-largest = Smallest to largest
sort-largest-to-smallest = Largest to smallest

operation-source-changed = This item changed since it was selected. Select it again and retry.
operation-destination-is-inside-source = Cannot place “{ $source }” inside itself at “{ $destination }”.
pane-copy-confirm-title = Copy to the other pane?
pane-move-confirm-title = Move to the other pane?
pane-transfer-details = { $selection } from { $source } to { $destination }
pane-destination-unavailable = The destination in the other pane is unavailable.
pane-source-unavailable = Some selected items could not be verified. Select them again to transfer them.

failed-operation-title = Failed operation
failed-operations-title = Failed operations
operation-copy-target = Copy { $selection } to { $destination }
operation-move-target = Move { $selection } to { $destination }
operation-trash-target = Move { $selection } to Trash
operation-delete-target = Permanently delete { $selection }

operation-destination-unverified = The destination could not be verified. The source is still in place.
operation-waiting-for-conflict = Waiting for a file conflict decision
operations-waiting-for-conflict = { $count ->
    [one] One operation is waiting for a file conflict decision
   *[other] { $count } operations are waiting for file conflict decisions
    }
transfer-cancelled-no-confirmed-output = No top-level items were confirmed as placed.
transfer-cancelled-placed = { $count ->
    [one] One top-level item was placed. A folder may be incomplete.
   *[other] { $count } top-level items were placed. Folders may be incomplete.
    }
gallery-close = Close preview
gallery-previous = Previous
gallery-next = Next
gallery-preview-loading = Loading preview…
gallery-preview-loading-detail = Showing a thumbnail while the detailed preview loads…
gallery-preview-thumbnail-only = Showing a thumbnail. The detailed preview could not load.
gallery-preview-unavailable = Preview unavailable. The file may be unreadable or exceed the preview limits.
gallery-preview-unsupported = This item has no supported preview.
gallery-preview-missing = The preview item is unavailable.
gallery-preview-ready = Preview ready
gallery-preview-announcement = { $filename }: { $status }
open-containing-folder = Open containing folder
close-details = Close details
active-pane = { $pane } (active)
pane-items-selected = { $count } selected
gallery-preview-thumbnail = Thumbnail preview
