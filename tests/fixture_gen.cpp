// Throwaway generator for the seeding test fixture, NOT part of the build.
//
// Produces a minimal BitTorrent v2 torrent with the Nodestone info-dictionary
// extension keys, plus the payload materialised on disk exactly the way the
// e2e seeding case lays it out. The committed artefacts are the .torrent and
// the payload; this program only exists so the fixture can be regenerated
// deterministically (see bindings/test-fixtures/seeding/README.md).
//
// Build:
//   g++ -std=c++17 -O1 -o fixture_gen fixture_gen.cpp \
//       -I<lt>/include -L<lt>/lib -ltorrent-rasterbar
//
// Run:
//   ./fixture_gen <output-dir>

#include <libtorrent/bencode.hpp>
#include <libtorrent/entry.hpp>
#include <libtorrent/create_torrent.hpp>
#include <libtorrent/hasher.hpp>
#include <libtorrent/load_torrent.hpp>
#include <libtorrent/sha1_hash.hpp>
#include <libtorrent/torrent_info.hpp>

#include <algorithm>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <map>
#include <stdexcept>
#include <string>
#include <vector>

namespace {

struct FixtureFile {
    std::string rel_path;  // path below the torrent name, host as first element
    std::string content;
};

int num_leafs_for(int blocks)
{
    int n = 1;
    while (n < blocks) n <<= 1;
    return n;
}

lt::sha256_hash hash_pair(lt::sha256_hash const& left, lt::sha256_hash const& right)
{
    lt::hasher256 hasher;
    hasher.update(left.data(), lt::sha256_hash::size());
    hasher.update(right.data(), lt::sha256_hash::size());
    return hasher.final();
}

lt::sha256_hash merkle_root_of(std::vector<lt::sha256_hash> leaves)
{
    while (leaves.size() > 1)
    {
        std::vector<lt::sha256_hash> next;
        next.reserve(leaves.size() / 2);
        for (std::size_t i = 0; i + 1 < leaves.size(); i += 2)
            next.push_back(hash_pair(leaves[i], leaves[i + 1]));
        leaves.swap(next);
    }
    return leaves.empty() ? lt::sha256_hash{} : leaves.front();
}

// Mirrors tests/e2e/e2e_test.cpp fill_v2_piece_hashes(): hashes in memory to
// avoid this libtorrent build's disk-io thread pool.
void fill_v2_piece_hashes(lt::create_torrent& creator,
                          std::map<std::string, std::string> const& contents)
{
    int const piece_size = 16 * 1024;
    int const block_size = 16 * 1024;
    int const blocks_per_piece = piece_size / block_size;

    auto const& file_list = creator.file_list();
    for (lt::file_index_t file(0); file < file_list.end_index(); ++file)
    {
        if (file_list[file].flags & lt::file_storage::flag_pad_file) continue;

        auto const found = contents.find(file_list[file].filename);
        if (found == contents.end())
            throw std::runtime_error("no content for fixture file " + file_list[file].filename);
        std::string const& data = found->second;

        std::size_t const total_blocks = (data.size() + block_size - 1) / block_size;
        int const num_leafs = num_leafs_for(static_cast<int>(total_blocks));
        int const piece_count = static_cast<int>((data.size() + piece_size - 1) / piece_size);

        for (int piece = 0; piece < piece_count; ++piece)
        {
            int const padded = data.size() < static_cast<std::size_t>(piece_size)
                ? num_leafs : blocks_per_piece;
            std::vector<lt::sha256_hash> leaves(static_cast<std::size_t>(padded));
            for (int block = 0; block < blocks_per_piece; ++block)
            {
                std::size_t const offset =
                    static_cast<std::size_t>(piece) * piece_size +
                    static_cast<std::size_t>(block) * block_size;
                if (offset >= data.size()) break;
                std::size_t const length =
                    std::min<std::size_t>(block_size, data.size() - offset);
                lt::hasher256 hasher(lt::span<char const>(data.data() + offset, length));
                leaves[static_cast<std::size_t>(block)] = hasher.final();
            }
            creator.set_hash2(file, lt::piece_index_t::diff_type(piece),
                              merkle_root_of(std::move(leaves)));
        }
    }
}

std::string to_hex(std::string const& raw)
{
    static char const* digits = "0123456789abcdef";
    std::string out;
    out.reserve(raw.size() * 2);
    for (unsigned char byte : raw)
    {
        out.push_back(digits[byte >> 4]);
        out.push_back(digits[byte & 0x0F]);
    }
    return out;
}

void write_file(std::filesystem::path const& path, std::string const& bytes)
{
    std::filesystem::create_directories(path.parent_path());
    std::ofstream out(path, std::ios::binary | std::ios::trunc);
    if (!out) throw std::runtime_error("cannot write " + path.string());
    out.write(bytes.data(), static_cast<std::streamsize>(bytes.size()));
}

}  // namespace

int main(int argc, char** argv)
{
    if (argc < 2)
    {
        std::cerr << "usage: fixture_gen <output-dir>\n";
        return 2;
    }

    std::filesystem::path const out_dir = argv[1];
    std::string const name = "nodestone-seed-fixture";

    // Deliberately small enough to be a sane repository fixture, but with two
    // files under two different host roots so the multi-file, multi-host path
    // mapping is exercised rather than the trivial single-file case.
    std::vector<FixtureFile> const files = {
        {"libraries.minecraft.net/fixture/alpha.txt",
         "nodestone seeding fixture: alpha\n"},
        {"piston-meta.mojang.com/fixture/beta.txt",
         "nodestone seeding fixture: beta\n"},
    };

    std::filesystem::path const workspace = out_dir / "workspace";
    std::vector<lt::create_file_entry> entries;
    std::map<std::string, std::string> contents;
    for (FixtureFile const& file : files)
    {
        std::string const torrent_path = name + "/" + file.rel_path;
        write_file(workspace / torrent_path, file.content);
        entries.emplace_back(torrent_path, static_cast<std::int64_t>(file.content.size()));
        contents.emplace(torrent_path, file.content);
    }

    lt::create_torrent creator(std::move(entries), 16 * 1024, lt::create_torrent::v2_only);
    fill_v2_piece_hashes(creator, contents);

    lt::entry torrent = creator.generate();
    lt::entry& info = torrent["info"];

    lt::entry scheme_list(lt::entry::list_type{});
    for (std::string const& scheme : {"http", "https"})
        scheme_list.list().push_back(lt::entry(scheme));
    info["ns-schemes"] = std::move(scheme_list);

    lt::entry mirror_dict(lt::entry::dictionary_type{});
    for (auto const& [host, prefixes] : std::map<std::string, std::vector<std::string>>{
             {"libraries.minecraft.net", {"https://example.invalid/maven"}},
             {"piston-meta.mojang.com", {"https://example.invalid/meta"}}})
    {
        lt::entry prefixes_entry(lt::entry::list_type{});
        for (std::string const& prefix : prefixes)
            prefixes_entry.list().push_back(lt::entry(prefix));
        mirror_dict[host] = std::move(prefixes_entry);
    }
    info["ns-mirrors"] = std::move(mirror_dict);

    std::vector<char> const encoded = lt::bencode(torrent);
    std::string const bytes(encoded.begin(), encoded.end());
    write_file(out_dir / "fixture.torrent", bytes);

    // Re-read the final bytes: injecting the extension keys changed the hash, so
    // the value printed here is the one a client will actually compute.
    lt::error_code ec;
    lt::load_torrent_limits limits;
    auto atp = lt::load_torrent_buffer(
        lt::span<char const>(bytes.data(), bytes.size()), ec, limits);
    if (ec) throw std::runtime_error("re-parsing the fixture torrent failed: " + ec.message());
    if (!atp.ti || !atp.ti->info_hashes().has_v2())
        throw std::runtime_error("the fixture torrent has no v2 info-hash");

    std::string const hash = to_hex(atp.ti->info_hashes().v2.to_string());
    write_file(out_dir / "torrenthash.txt", hash + "\n");
    std::cout << "torrenthash: " << hash << "\n";
    std::cout << "torrent    : " << (out_dir / "fixture.torrent").string() << "\n";
    std::cout << "payload    : " << (workspace / name).string() << "\n";
    return 0;
}
