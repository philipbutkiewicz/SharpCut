// Implib.so ends the process when a library is missing. With these, the first call fails instead.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>

static long nothing(void) { return 0; }
static long failure(void) { return -ENODEV; }
static const char *reason(void) { return "library not installed"; }
// A failure makes FFmpeg clean up what it has not made yet, and Xlib ends the process.
static int no_adaptors(void *display, unsigned long window, unsigned *count, void **list) {
	*count = 0;
	*list = NULL;
	return 0;
}

static const struct {
	const char *symbol;
	void *function;
} missing[] = {
	{ "drmGetDevice", failure },
	{ "snd_device_name_hint", failure },
	{ "snd_pcm_open", failure },
	{ "snd_strerror", reason },
	{ "vdp_device_create_x11", failure },
	{ "xcb_connection_has_error", failure },
	{ "XvQueryAdaptors", no_adaptors },
};

void *on_demand_open(const char *name) {
	char packaged[64];
	void *library;
	// The packaged libva-drm needs the libva that is in use.
	if (!strncmp(name, "libva-", 6))
		on_demand_open("libva.so.2");
	library = dlopen(name, RTLD_LAZY | RTLD_NODELETE);
	if (!library) {
		snprintf(packaged, sizeof(packaged), "$ORIGIN/../fallback/%s", name);
		library = dlopen(packaged, RTLD_LAZY | RTLD_NODELETE);
	}
	return library ? library : dlopen(NULL, RTLD_LAZY);
}

void *on_demand_find(void *library, const char *symbol) {
	void *function = dlsym(library, symbol);
	// libva before 2.21; the arguments are the same but for the flags at the end.
	if (!function && !strcmp(symbol, "vaMapBuffer2"))
		function = dlsym(library, "vaMapBuffer");
	for (size_t i = 0; !function && i < sizeof(missing) / sizeof(*missing); i++)
		if (!strcmp(symbol, missing[i].symbol))
			function = missing[i].function;
	return function ? function : nothing;
}
