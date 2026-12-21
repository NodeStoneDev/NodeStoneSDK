// Build-time probe: prints the layout fingerprint compiled with the same
// headers and trim defines as the libtorrent build. build.rs runs it and
// embeds the value into the generated nse_layout.h.
#include "nse_layout_fingerprint.h"

#include <cstdio>

int main()
{
    std::printf("%016llx\n", static_cast<unsigned long long>(nse_layout::fingerprint()));
    return 0;
}
