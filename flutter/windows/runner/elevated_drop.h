#ifndef RUNNER_ELEVATED_DROP_H_
#define RUNNER_ELEVATED_DROP_H_

#include <flutter/binary_messenger.h>
#include <windows.h>

// When the process runs elevated, UIPI blocks OLE drag-and-drop from the
// unelevated Explorer, so desktop_drop never hears of a drop. For that case
// only, swap its OLE target on `view` for WM_DROPFILES, let that message through
// the filter, and replay each drop on the "desktop_drop" channel as the plugin
// would. Does nothing when the process is not elevated.
void ZhidieAcceptElevatedDrops(HWND view, flutter::BinaryMessenger* messenger);

#endif  // RUNNER_ELEVATED_DROP_H_
