/*
 * Network cost detection, the upload policy, and the gate that enforces it.
 *
 * The upload budget alone cannot express "do not upload": throttling the
 * session to one byte per second still leaves DHT, tracker announces and LSD
 * running, and a one-byte-per-second connection cannot finish a BitTorrent
 * handshake before the ten second timeout, so it only wastes a connection.
 * Staying off the wire means not being in the swarm, which is why a metered
 * link pauses seeding torrents instead of slowing them down.
 *
 * Everything here is free of libtorrent types on purpose: the rate is a pure
 * function of (limits, budget, cost) and the gate is a record of the hashes it
 * paused, so both are testable without a session.
 */

#include "internal.h"

#if defined(_WIN32)
#  ifndef WIN32_LEAN_AND_MEAN
#    define WIN32_LEAN_AND_MEAN
#  endif
#  ifndef NOMINMAX
#    define NOMINMAX
#  endif
#  ifndef _WIN32_WINNT
#    define _WIN32_WINNT 0x0601 /* The Network List Manager is a Windows 7 API. */
#  endif
#  include <windows.h>
#  include <objbase.h>
#  include <initguid.h>
#  include <netlistmgr.h>
#endif

namespace nodestone {
namespace detail {

namespace {

#if defined(_WIN32)

/**
 * Whether a Network List Manager cost mask means "this link costs the user".
 *
 * UNRESTRICTED (0x1) and CONGESTED (0x20000) are left out: congestion is a
 * speed problem, not a bill. FIXED and VARIABLE are capped or per-byte plans,
 * the two *DATALIMIT bits mean the cap is reached or nearly reached, and
 * ROAMING usually bills per megabyte.
 */
bool cost_is_metered(DWORD cost)
{
    DWORD const expensive = NLM_CONNECTION_COST_FIXED | NLM_CONNECTION_COST_VARIABLE |
                            NLM_CONNECTION_COST_OVERDATALIMIT |
                            NLM_CONNECTION_COST_APPROACHINGDATALIMIT |
                            NLM_CONNECTION_COST_ROAMING;
    return (cost & expensive) != 0;
}

bool variant_true(VARIANT_BOOL value)
{
    return value != VARIANT_FALSE;
}

class WindowsNetworkCostSource final : public NetworkCostSource {
public:
    NetworkCost probe() override;
};

NetworkCost WindowsNetworkCostSource::probe()
{
    // A library must not assume it owns the thread's COM apartment. Asking for
    // an MTA is the right default; RPC_E_CHANGED_MODE means the host already
    // initialised COM and chose STA, which still works for an in-process
    // object, so we carry on and simply do not uninitialise on our behalf.
    HRESULT const started = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    bool const owned = SUCCEEDED(started);
    if (FAILED(started) && started != RPC_E_CHANGED_MODE) return NetworkCost::Unknown;

    NetworkCost result = NetworkCost::Unknown;
    INetworkListManager* manager = nullptr;
    INetworkCostManager* cost_manager = nullptr;

    HRESULT hr = CoCreateInstance(CLSID_NetworkListManager, nullptr, CLSCTX_ALL,
                                  IID_INetworkListManager, reinterpret_cast<void**>(&manager));
    if (SUCCEEDED(hr) && manager != nullptr) {
        VARIANT_BOOL connected = VARIANT_FALSE;
        if (SUCCEEDED(manager->IsConnectedToInternet(&connected)) && !variant_true(connected)) {
            // Nothing can be uploaded over a link that is down, so fail open:
            // an offline machine must never look like a metered one.
            result = NetworkCost::Unmetered;
        } else if (SUCCEEDED(manager->QueryInterface(
                       IID_INetworkCostManager, reinterpret_cast<void**>(&cost_manager))) &&
                   cost_manager != nullptr) {
            // A null destination asks for the machine's current connection. The
            // interface is missing on Windows 7, where the QI fails and the
            // answer stays Unknown.
            DWORD cost = NLM_CONNECTION_COST_UNKNOWN;
            if (SUCCEEDED(cost_manager->GetCost(&cost, nullptr))) {
                result = cost_is_metered(cost) ? NetworkCost::Metered : NetworkCost::Unmetered;
            }
        }
    }

    if (cost_manager != nullptr) cost_manager->Release();
    if (manager != nullptr) manager->Release();
    if (owned) CoUninitialize();
    return result;
}

#endif /* _WIN32 */

} // namespace

StaticNetworkCostSource::StaticNetworkCostSource(NetworkCost cost)
    : m_cost(cost)
{
}

NetworkCost StaticNetworkCostSource::probe()
{
    return m_cost;
}

void StaticNetworkCostSource::set(NetworkCost cost)
{
    m_cost = cost;
}

std::unique_ptr<NetworkCostSource> make_platform_network_cost_source()
{
#if defined(_WIN32)
    return std::unique_ptr<NetworkCostSource>(new WindowsNetworkCostSource());
#else
    // There is no cost signal without a D-Bus dependency, and this SDK does not
    // take one: launchers on other platforms call Client::set_network_cost().
    return nullptr;
#endif
}

char const* network_cost_name(NetworkCost cost) noexcept
{
    switch (cost) {
    case NetworkCost::Unknown: return "unknown";
    case NetworkCost::Unmetered: return "unmetered";
    case NetworkCost::Metered: return "metered";
    }
    return "unknown";
}

std::int64_t effective_upload_rate(UploadLimits const& limits, bool budget_spent,
                                   NetworkCost cost, UploadPolicy const& policy)
{
    // A spent budget keeps the documented behaviour: connections stay up and
    // only the payload stops, until the counter rolls over at UTC midnight.
    if (budget_spent) return 1;

    // Refusing to upload while downloading is the only policy that changes the
    // session-wide rate; refusing to seed is enforced by pausing instead.
    if (cost == NetworkCost::Metered && !policy.upload_while_downloading) return 1;

    return limits.rate_limit > 0 ? limits.rate_limit : 0;
}

char const* SeedGate::refusal(NetworkCost cost, UploadPolicy const& policy)
{
    if (cost == NetworkCost::Metered && !policy.seed_on_metered) {
        return "the network is metered and the upload policy forbids seeding on it";
    }
    return nullptr;
}

std::size_t SeedGate::remember(std::set<std::string> const& torrenthashes)
{
    std::size_t fresh = 0;
    for (std::string const& torrenthash : torrenthashes) {
        if (m_paused.insert(torrenthash).second) ++fresh;
    }
    return fresh;
}

bool SeedGate::forget(std::string const& torrenthash)
{
    return m_paused.erase(torrenthash) > 0;
}

void SeedGate::clear()
{
    m_paused.clear();
}

std::set<std::string> const& SeedGate::paused() const
{
    return m_paused;
}

} // namespace detail
} // namespace nodestone
