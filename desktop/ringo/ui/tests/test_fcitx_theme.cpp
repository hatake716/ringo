// Native integration verifier for Fcitx5 macOS accent themes.
// Validates that fcitx::readFromIni correctly parses all canonical keys
// produced by gen_fcitx (space_around_delimiters=False).
//
// Usage: fcitx-theme-probe THEME_DIR EXPECTED_BACKGROUND EXPECTED_FOREGROUND MODE
// Exit 0 on success; nonzero on any missing/mismatched key with stderr detail.

#include <fcitx-config/iniparser.h>
#include <fcitx-config/rawconfig.h>

#include <cstdlib>
#include <cstring>
#include <fstream>
#include <iostream>
#include <string>

static int fail(const std::string& key, const std::string& expected,
                const std::string& actual) {
    std::cerr << "FAIL: " << key << " expected '" << expected
              << "' got '" << actual << "'\n";
    return 1;
}

static int fail_missing(const std::string& key) {
    std::cerr << "FAIL: missing key '" << key << "'\n";
    return 1;
}

static int check(const fcitx::RawConfig& cfg, const std::string& path,
                 const std::string& expected) {
    const std::string* v = cfg.valueByPath(path);
    if (!v) return fail_missing(path);
    if (*v != expected) return fail(path, expected, *v);
    return 0;
}

int main(int argc, char* argv[]) {
    if (argc != 5) {
        std::cerr << "Usage: " << argv[0]
                  << " THEME_DIR EXPECTED_BACKGROUND EXPECTED_FOREGROUND MODE\n";
        return 2;
    }
    std::string theme_dir = argv[1];
    std::string exp_bg    = argv[2];
    std::string exp_fg    = argv[3];
    std::string mode      = argv[4];

    // Derive expected variant name from directory basename
    std::string basename;
    {
        std::string p = theme_dir;
        while (!p.empty() && p.back() == '/') p.pop_back();
        auto pos = p.rfind('/');
        basename = (pos == std::string::npos) ? p : p.substr(pos + 1);
    }

    std::string conf_path = theme_dir + "/theme.conf";
    std::ifstream in(conf_path);
    if (!in) {
        std::cerr << "FAIL: cannot open " << conf_path << "\n";
        return 1;
    }

    fcitx::RawConfig cfg;
    fcitx::readFromIni(cfg, in);

    int rc = 0;

    // Metadata/Name
    rc |= check(cfg, "Metadata/Name", basename);

    // Background images
    rc |= check(cfg, "InputPanel/Background/Image", "panel.png");
    rc |= check(cfg, "Menu/Background/Image", "panel.png");

    // Highlight images
    rc |= check(cfg, "InputPanel/Highlight/Image", "highlight.png");
    rc |= check(cfg, "Menu/Highlight/Image", "highlight.png");

    // Prev/Next images
    rc |= check(cfg, "InputPanel/PrevPage/Image", "prev.png");
    rc |= check(cfg, "InputPanel/NextPage/Image", "next.png");

    // TextMargin: Left8 Right8 Top7 Bottom7 (both InputPanel and Menu)
    for (const auto& sec : {"InputPanel", "Menu"}) {
        std::string base = std::string(sec) + "/TextMargin";
        rc |= check(cfg, base + "/Left", "8");
        rc |= check(cfg, base + "/Right", "8");
        rc |= check(cfg, base + "/Top", "7");
        rc |= check(cfg, base + "/Bottom", "7");
    }

    // ContentMargin: Left12 Right12 Top10 Bottom10 (both)
    for (const auto& sec : {"InputPanel", "Menu"}) {
        std::string base = std::string(sec) + "/ContentMargin";
        rc |= check(cfg, base + "/Left", "12");
        rc |= check(cfg, base + "/Right", "12");
        rc |= check(cfg, base + "/Top", "10");
        rc |= check(cfg, base + "/Bottom", "10");
    }

    // Background/Margin: four 13 (both)
    for (const auto& sec : {"InputPanel", "Menu"}) {
        std::string base = std::string(sec) + "/Background/Margin";
        rc |= check(cfg, base + "/Left", "13");
        rc |= check(cfg, base + "/Right", "13");
        rc |= check(cfg, base + "/Top", "13");
        rc |= check(cfg, base + "/Bottom", "13");
    }

    // Highlight/Margin: four 12 (both)
    for (const auto& sec : {"InputPanel", "Menu"}) {
        std::string base = std::string(sec) + "/Highlight/Margin";
        rc |= check(cfg, base + "/Left", "12");
        rc |= check(cfg, base + "/Right", "12");
        rc |= check(cfg, base + "/Top", "12");
        rc |= check(cfg, base + "/Bottom", "12");
    }

    // Colors
    rc |= check(cfg, "InputPanel/HighlightBackgroundColor", exp_bg);
    rc |= check(cfg, "InputPanel/HighlightCandidateColor", exp_fg);
    rc |= check(cfg, "InputPanel/HighlightColor", exp_fg);
    rc |= check(cfg, "InputPanel/HighlightCandidateLabelColor", exp_fg);
    rc |= check(cfg, "InputPanel/HighlightCandidateCommentColor", exp_fg);
    rc |= check(cfg, "Menu/HighlightCandidateColor", exp_fg);

    // NormalColor depends on mode
    std::string normal_color = (mode == "dark") ? "#f5f5f7" : "#000000d9";
    rc |= check(cfg, "InputPanel/NormalColor", normal_color);
    rc |= check(cfg, "Menu/NormalColor", normal_color);

    // ScaleWithDPI
    rc |= check(cfg, "Metadata/ScaleWithDPI", "True");

    return rc;
}
