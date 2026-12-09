#pragma once

#include <optional>
#include <string>

#include "pipeduck/config.hpp"

namespace pipeduck {

enum class Command {
    Tray,
    Status,
    ConfigPath,
    InitConfig,
    Sources,
    SelectSource,
    MicSources,
    SelectMic,
    Profiles,
    ProfileSave,
    ProfileSelect,
    ProfileDelete,
    Tune,
    TuneGui,
    Route,
    RouteOnce,
    Help,
    Version,
};

struct CliOptions {
    Command command = Command::Tray;
    std::optional<int> duck_percent;
    std::optional<double> vad_threshold;
    std::optional<double> mic_vad_threshold;
    std::optional<int> hold_ms;
    std::optional<int> fade_ms;
    std::optional<Trigger> trigger;
    std::optional<unsigned> sink_input_index;
    std::optional<std::string> source_query;
    std::optional<std::string> profile_name;
    unsigned seconds = 5;
    bool yes_really_route = false;

    bool has_setting_overrides() const {
        return duck_percent.has_value() || vad_threshold.has_value() ||
               mic_vad_threshold.has_value() || hold_ms.has_value() || fade_ms.has_value() ||
               trigger.has_value();
    }
};

CliOptions parse_cli(int argc, char** argv);
std::string usage_text();

} // namespace pipeduck
