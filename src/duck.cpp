#include "pipeduck/duck.hpp"

#include <algorithm>
#include <chrono>
#include <cmath>
#include <future>
#include <iostream>
#include <memory>
#include <optional>
#include <stdexcept>
#include <thread>

#include "pipeduck/identity.hpp"
#include "pipeduck/pipewire.hpp"
#include "pipeduck/pulse.hpp"
#include "pipeduck/routing.hpp"
#include "pipeduck/vad.hpp"

namespace pipeduck {
namespace {

constexpr auto kWaitingPoll = std::chrono::milliseconds(500);
constexpr auto kTickInterval = std::chrono::milliseconds(25);
constexpr auto kSourceCheckInterval = std::chrono::milliseconds(500);
constexpr auto kRouteRefreshInterval = std::chrono::milliseconds(500);
constexpr auto kSinkCheckInterval = std::chrono::milliseconds(500);
constexpr auto kLinkCheckInterval = std::chrono::milliseconds(2000);
constexpr int kLinkFailureLimit = 2;
constexpr auto kConfigReloadInterval = std::chrono::milliseconds(250);
constexpr auto kVadAttack = std::chrono::milliseconds(40);
// How long the last measured energy stays valid when no new capture buffer
// arrived. Larger graph quantums deliver buffers less often than the control
// tick, and that gap must not look like silence.
constexpr auto kEnergyStaleAfter = std::chrono::milliseconds(250);

// Tracks the freshest energy reading of one capture stream.
class EnergyTracker {
public:
    double sample(const VoiceActivityMonitor& monitor, std::chrono::steady_clock::time_point now) {
        const uint64_t frames = monitor.frames();
        if (frames != last_frames_) {
            last_frames_ = frames;
            last_energy_ = monitor.energy();
            last_update_ = now;
            has_update_ = true;
        } else if (!has_update_ || now - last_update_ > kEnergyStaleAfter) {
            return 0.0;
        }
        return last_energy_;
    }

private:
    uint64_t last_frames_ = 0;
    double last_energy_ = 0.0;
    std::chrono::steady_clock::time_point last_update_{};
    bool has_update_ = false;
};
constexpr auto kInitialRoutingBackoff = std::chrono::milliseconds(500);
constexpr auto kMaxRoutingBackoff = std::chrono::milliseconds(4000);

void interruptible_sleep(const std::atomic<bool>& stop, std::chrono::milliseconds duration) {
    const auto deadline = std::chrono::steady_clock::now() + duration;
    while (!stop.load() && std::chrono::steady_clock::now() < deadline) {
        std::this_thread::sleep_for(std::chrono::milliseconds(50));
    }
}

std::optional<CaptureTarget> find_mic_target(const PulseCtl& pulse, const Config& config) {
    const auto sources = pulse.sources();
    std::vector<Source> candidates;
    for (const auto& source : sources) {
        if (!source.is_monitor) {
            candidates.push_back(source);
        }
    }
    if (candidates.empty()) {
        return std::nullopt;
    }

    std::optional<Source> selected;
    if (config.mic_source.has_value() && config.mic_source->name.has_value()) {
        for (const auto& source : candidates) {
            if (source.name == *config.mic_source->name) {
                selected = source;
                break;
            }
        }
    }
    if (!selected.has_value()) {
        try {
            const std::string default_source = pulse.default_source_name();
            for (const auto& source : candidates) {
                if (source.name == default_source) {
                    selected = source;
                    break;
                }
            }
        } catch (const std::exception&) {
        }
    }
    if (!selected.has_value()) {
        selected = candidates.front();
    }

    CaptureTarget target;
    target.label = selected->description.empty() ? selected->name : selected->description;
    const auto node_name = selected->properties.find("node.name");
    if (node_name != selected->properties.end() && !node_name->second.empty()) {
        target.node_name = node_name->second;
    } else {
        target.node_name = selected->name;
    }
    target.sink_monitor = false;
    return target;
}

bool same_stream(const CaptureTarget& left, const CaptureTarget& right) {
    if (left.object_serial.has_value() && right.object_serial.has_value()) {
        return *left.object_serial == *right.object_serial;
    }
    return left.node_name == right.node_name;
}

std::string capture_label(const std::optional<CallTarget>& call,
                          const std::optional<CaptureTarget>& mic) {
    std::string label;
    if (call.has_value()) {
        label = "call: " + call->label;
    }
    if (mic.has_value()) {
        if (!label.empty()) {
            label += " + ";
        }
        label += "mic: " + mic->label;
    }
    return label;
}

enum class SessionEnd { StopRequested, SourceChanged, SinkChanged, RoutingFailed };

CallTarget call_target_for(const SinkInput& input) {
    const AudioIdentity identity = input.identity();
    const std::string label = "#" + std::to_string(input.index) + " " + source_label(identity);
    CaptureTarget capture;
    capture.label = label;
    capture.node_name = identity.node_name;
    const auto serial = input.properties.find("object.serial");
    if (serial != input.properties.end() && !serial->second.empty()) {
        capture.object_serial = serial->second;
    }
    capture.sink_monitor = true;
    return CallTarget{std::move(capture), label};
}

} // namespace

std::optional<CallTarget> find_call_target(const std::vector<SinkInput>& inputs,
                                           const ConfiguredSource& source) {
    // An exact identity match always wins over a fuzzy voice-variant match,
    // regardless of the order the server lists the streams in.
    for (const auto& input : inputs) {
        if (input.identity().matches_configured_source_exactly(source)) {
            return call_target_for(input);
        }
    }
    for (const auto& input : inputs) {
        if (input.identity().matches_configured_source(source)) {
            return call_target_for(input);
        }
    }
    return std::nullopt;
}

CallMatch resolve_call_target(const std::vector<SinkInput>& inputs,
                              const ConfiguredSource& source) {
    CallMatch match;
    if (const auto exact = find_call_target(inputs, source); exact.has_value()) {
        match.target = exact;
        match.source = source;
        return match;
    }

    // The configured stream is gone. Accept a single remaining stream with the
    // same stable application identity: that is what a stream re-created by the
    // same application looks like. Anything ambiguous stays unmatched.
    const SinkInput* candidate = nullptr;
    for (const auto& input : inputs) {
        if (!input.identity().matches_stable_source(source)) {
            continue;
        }
        if (candidate != nullptr) {
            return match;
        }
        candidate = &input;
    }
    if (candidate == nullptr) {
        return match;
    }

    match.target = call_target_for(*candidate);
    // Pin the exact identity of the recovered stream so routing keeps excluding
    // it from ducking.
    match.source = configured_source_from_identity(match.target->label, candidate->identity());
    match.rematched = true;
    return match;
}

DuckingSettings DuckingSettings::normalized() const {
    DuckingSettings result = *this;
    result.duck_percent = std::clamp(result.duck_percent, 0, 100);
    const double vad_fallback = DuckingSettings{}.vad_threshold;
    result.vad_threshold = std::clamp(
        std::isfinite(result.vad_threshold) ? result.vad_threshold : vad_fallback, 0.0025, 0.2);
    result.mic_vad_threshold = std::clamp(
        std::isfinite(result.mic_vad_threshold) ? result.mic_vad_threshold : vad_fallback, 0.0025,
        0.2);
    if (result.mic_follows_call) {
        result.mic_vad_threshold = result.vad_threshold;
    }
    result.hold_ms = std::clamp(result.hold_ms, 0, 4000);
    result.attack_fade_ms = std::clamp(result.attack_fade_ms, 0, 2000);
    result.release_fade_ms = std::clamp(result.release_fade_ms, 0, 3000);
    return result;
}

DuckingSettings DuckingSettings::from_config(const Config& config) {
    DuckingSettings settings;
    settings.duck_percent = config.duck_percent;
    settings.vad_threshold = config.vad_threshold;
    settings.mic_follows_call = !config.mic_vad_threshold.has_value();
    settings.mic_vad_threshold = config.mic_vad_threshold.value_or(config.vad_threshold);
    settings.hold_ms = config.hold_ms;
    settings.attack_fade_ms = config.attack_fade_ms;
    settings.release_fade_ms = config.release_fade_ms;
    settings.trigger = config.trigger;
    return settings.normalized();
}

void DuckingSettings::apply_to(Config& config) const {
    const DuckingSettings settings = normalized();
    config.duck_percent = settings.duck_percent;
    config.vad_threshold = settings.vad_threshold;
    if (settings.mic_follows_call) {
        config.mic_vad_threshold.reset();
    } else {
        config.mic_vad_threshold = settings.mic_vad_threshold;
    }
    config.hold_ms = settings.hold_ms;
    config.attack_fade_ms = settings.attack_fade_ms;
    config.release_fade_ms = settings.release_fade_ms;
    config.trigger = settings.trigger;
}

SettingsStore::SettingsStore(DuckingSettings settings) : settings_(settings.normalized()) {}

DuckingSettings SettingsStore::get() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return settings_.normalized();
}

void SettingsStore::set(const DuckingSettings& settings) {
    std::lock_guard<std::mutex> lock(mutex_);
    settings_ = settings.normalized();
}

void ensure_route_acknowledged(const std::string& command, bool yes_really_route) {
    if (!yes_really_route) {
        throw std::runtime_error(command +
                                 " changes the live PipeWire graph; use --yes-really-route");
    }
}

void run_until_stopped(const std::atomic<bool>& stop, SettingsStore& settings, bool reload_config,
                       const DuckingCallback& on_event) {
    bool waiting_reported = false;
    std::string reported_rematch;

    const auto report_waiting = [&](const std::string& message) {
        if (!waiting_reported) {
            DuckingEvent event;
            event.type = DuckingEventType::WaitingForSource;
            event.message = message;
            on_event(event);
            waiting_reported = true;
        }
    };

    auto routing_backoff = kInitialRoutingBackoff;
    auto capture_backoff = kInitialRoutingBackoff;
    while (!stop.load()) {
        if (reload_config) {
            try {
                settings.set(DuckingSettings::from_config(Config::load_or_default()));
            } catch (const std::exception&) {
                // Keep the last good settings while the file is being edited.
            }
        }

        Config config;
        try {
            config = Config::load_or_default();
        } catch (const std::exception& error) {
            report_waiting("Waiting for a valid config: " + std::string(error.what()));
            std::this_thread::sleep_for(kWaitingPoll);
            continue;
        }
        const DuckingSettings current = settings.get();
        const Trigger trigger = current.trigger;

        const bool wants_call = trigger == Trigger::Call || trigger == Trigger::Both;
        const bool wants_mic = trigger == Trigger::Mic || trigger == Trigger::Both;

        std::optional<CallTarget> call;
        std::optional<CaptureTarget> mic;
        std::optional<ConfiguredSource> exclusion;

        // Exact identity of the stream currently standing in for the configured
        // source. Set when the configured stream was re-created by the same
        // application after the call moved away and back (issue #35).
        ConfiguredSource call_source;
        bool have_call_source = false;

        if (config.voice_source.has_value()) {
            try {
                const CallMatch match =
                    resolve_call_target(PulseCtl{false}.sink_inputs(), *config.voice_source);
                if (match.target.has_value()) {
                    // The configured call stream is excluded from ducking even in
                    // microphone-only mode, and its sink becomes the routing target.
                    call_source = match.source;
                    have_call_source = true;
                    exclusion = match.source;
                    if (wants_call) {
                        call = match.target;
                    }
                    if (match.rematched && match.target->label != reported_rematch) {
                        reported_rematch = match.target->label;
                        DuckingEvent event;
                        event.type = DuckingEventType::Message;
                        event.message =
                            "The configured source was re-created; matching " + match.target->label;
                        on_event(event);
                    }
                }
            } catch (const std::exception&) {
            }
        }
        if (wants_call && trigger == Trigger::Call && !call.has_value()) {
            report_waiting("Waiting for the configured voice-call stream");
            std::this_thread::sleep_for(kWaitingPoll);
            continue;
        }

        std::string mic_note;
        if (wants_mic) {
            try {
                mic = find_mic_target(PulseCtl{false}, config);
                if (config.mic_source.has_value() && config.mic_source->name.has_value() &&
                    mic.has_value()) {
                    const auto sources = PulseCtl{false}.sources();
                    bool configured_found = false;
                    for (const auto& source : sources) {
                        if (!source.is_monitor && source.name == *config.mic_source->name) {
                            configured_found = true;
                            break;
                        }
                    }
                    if (!configured_found) {
                        mic_note = "Configured microphone is not available; using " + mic->label;
                    }
                }
            } catch (const std::exception& error) {
                if (trigger == Trigger::Mic) {
                    report_waiting(std::string("Waiting for a microphone: ") + error.what());
                    std::this_thread::sleep_for(kWaitingPoll);
                    continue;
                }
                mic_note = std::string("Microphone unavailable: ") + error.what();
            }
        }

        if (!call.has_value() && !mic.has_value()) {
            report_waiting("Waiting for a voice source");
            std::this_thread::sleep_for(kWaitingPoll);
            continue;
        }
        waiting_reported = false;

        if (!mic_note.empty()) {
            DuckingEvent event;
            event.type = DuckingEventType::Message;
            event.message = mic_note;
            on_event(event);
        }

        // Start capture before touching the audio graph: a capture failure must
        // never move every application's audio onto a new sink and back.
        std::unique_ptr<VoiceActivityMonitor> call_monitor;
        std::unique_ptr<VoiceActivityMonitor> mic_monitor;
        try {
            if (call.has_value()) {
                call_monitor = VoiceActivityMonitor::start(call->capture);
            }
            if (mic.has_value()) {
                mic_monitor = VoiceActivityMonitor::start(*mic);
            }
        } catch (const std::exception& error) {
            if (call_monitor != nullptr) {
                call_monitor->stop();
            }
            DuckingEvent event;
            event.type = DuckingEventType::Message;
            event.message = std::string("Voice capture failed: ") + error.what();
            on_event(event);
            interruptible_sleep(stop, capture_backoff);
            capture_backoff = std::min(capture_backoff * 2, kMaxRoutingBackoff);
            continue;
        }
        capture_backoff = kInitialRoutingBackoff;

        std::optional<RouteSession> session;
        try {
            // The worker must never block on a `pactl` fallback. If the
            // event-driven backend is unavailable, start() fails fast and the
            // outer loop retries with backoff.
            RoutingEngine engine(exclusion, config.mic_source, make_pulse_routing_backend(false));
            session.emplace(engine.start());
            routing_backoff = kInitialRoutingBackoff;
        } catch (const std::exception& error) {
            if (call_monitor != nullptr) {
                call_monitor->stop();
            }
            if (mic_monitor != nullptr) {
                mic_monitor->stop();
            }
            DuckingEvent event;
            event.type = DuckingEventType::RoutingFailed;
            event.message = error.what();
            on_event(event);
            interruptible_sleep(stop, routing_backoff);
            routing_backoff = std::min(routing_backoff * 2, kMaxRoutingBackoff);
            continue;
        }

        const std::string label = capture_label(call, mic);
        {
            DuckingEvent event;
            event.type = DuckingEventType::Started;
            event.label = label;
            event.threshold = current.vad_threshold;
            event.start_threshold = vad_start_threshold(current.vad_threshold);
            event.mic_threshold = current.mic_vad_threshold;
            event.mic_start_threshold = vad_start_threshold(current.mic_vad_threshold);
            event.hold_ms = current.hold_ms;
            on_event(event);
        }

        VadState call_vad;
        VadState mic_vad;
        EnergyTracker call_energy;
        EnergyTracker mic_energy;
        bool ducked = false;
        bool volume_degraded = false;
        bool route_refresh_failed = false;
        std::optional<int> applied_duck_percent;
        auto next_source_check = std::chrono::steady_clock::now();
        auto next_route_refresh = std::chrono::steady_clock::now();
        auto next_sink_check = std::chrono::steady_clock::now();
        auto next_link_check = std::chrono::steady_clock::now();
        std::future<bool> link_check;
        int link_failures = 0;
        auto next_config_reload = std::chrono::steady_clock::now();
        SessionEnd end = SessionEnd::StopRequested;

        // Locates the stream that currently stands in for the configured
        // source. Returns false when the graph could not be inspected, so a
        // transient backend hiccup is not mistaken for a vanished stream.
        const auto lookup_call = [&](std::optional<CallTarget>& out) {
            if (!have_call_source) {
                out.reset();
                return true;
            }
            try {
                out = resolve_call_target(PulseCtl{false}.sink_inputs(), call_source).target;
                return true;
            } catch (const std::exception&) {
                return false;
            }
        };

        const auto report_degraded = [&](bool& flag, const std::string& message) {
            if (flag) {
                return;
            }
            flag = true;
            DuckingEvent event;
            event.type = DuckingEventType::Degraded;
            event.message = message;
            on_event(event);
        };

        while (!stop.load()) {
            const auto now = std::chrono::steady_clock::now();

            if (reload_config && now >= next_config_reload) {
                try {
                    const Config fresh = Config::load_or_default();
                    settings.set(DuckingSettings::from_config(fresh));
                    if (fresh.trigger != config.trigger ||
                        fresh.voice_source != config.voice_source ||
                        fresh.mic_source != config.mic_source) {
                        end = SessionEnd::SourceChanged;
                        break;
                    }
                } catch (const std::exception&) {
                }
                next_config_reload = now + kConfigReloadInterval;
            }

            if (now >= next_source_check) {
                std::optional<CallTarget> current_call;
                if (lookup_call(current_call)) {
                    if (call.has_value() && (!current_call.has_value() ||
                                             !same_stream(current_call->capture, call->capture))) {
                        end = SessionEnd::SourceChanged;
                        break;
                    }
                    if (!call.has_value() && trigger == Trigger::Both && have_call_source &&
                        current_call.has_value()) {
                        // A call may start after mic ducking is already running.
                        end = SessionEnd::SourceChanged;
                        break;
                    }
                }
                next_source_check = now + kSourceCheckInterval;
            }

            if (now >= next_route_refresh) {
                try {
                    session->route_existing_outputs(exclusion);
                    route_refresh_failed = false;
                } catch (const std::exception& error) {
                    report_degraded(route_refresh_failed,
                                    std::string("Could not refresh routed streams: ") +
                                        error.what());
                }
                next_route_refresh = now + kRouteRefreshInterval;
            }

            if (now >= next_sink_check) {
                try {
                    const PulseCtl pulse(false);
                    const std::string default_sink = pulse.default_sink_name();
                    if (!default_sink.empty() && default_sink != session->real_sink_name() &&
                        default_sink != session->virtual_sink_name()) {
                        end = SessionEnd::SinkChanged;
                        break;
                    }
                    if (session->check_graph() != GraphHealth::Healthy) {
                        end = SessionEnd::RoutingFailed;
                        break;
                    }
                } catch (const std::exception&) {
                    // The audio backend disappeared; rebuild against whatever
                    // default sink is available when it returns.
                    end = SessionEnd::RoutingFailed;
                    break;
                }
                next_sink_check = now + kSinkCheckInterval;
            }

            // Verifying links shells out to pw-link, which can take seconds on a
            // loaded system. Run it off the control thread so VAD sampling and
            // fades never wait for it, and only give up after repeated failures.
            if (link_check.valid() &&
                link_check.wait_for(std::chrono::seconds(0)) == std::future_status::ready) {
                if (link_check.get()) {
                    link_failures = 0;
                } else if (++link_failures >= kLinkFailureLimit) {
                    end = SessionEnd::RoutingFailed;
                    break;
                }
            }
            if (!link_check.valid() && now >= next_link_check) {
                RouteSession* routed = &*session;
                link_check = std::async(std::launch::async,
                                        [routed] { return routed->ensure_monitor_links(); });
                next_link_check = now + kLinkCheckInterval;
            }

            const DuckingSettings active_settings = settings.get();
            bool voice_active = false;
            double level = 0.0;

            if (call_monitor != nullptr && call_monitor->audio_seen()) {
                const double energy = call_energy.sample(*call_monitor, now);
                if (call_vad.step(energy, active_settings.vad_threshold, kVadAttack,
                                  std::chrono::milliseconds(active_settings.hold_ms))) {
                    voice_active = true;
                }
                level = std::max(level, energy);
            }
            if (mic_monitor != nullptr && mic_monitor->audio_seen()) {
                const double energy = mic_energy.sample(*mic_monitor, now);
                if (mic_vad.step(energy, active_settings.mic_vad_threshold, kVadAttack,
                                 std::chrono::milliseconds(active_settings.hold_ms))) {
                    voice_active = true;
                }
                level = std::max(level, energy);
            }

            if (voice_active != ducked) {
                const bool started =
                    voice_active ? session->start_ramp(active_settings.duck_percent,
                                                       active_settings.attack_fade_ms)
                                 : session->start_ramp(100.0, active_settings.release_fade_ms);
                if (!started) {
                    report_degraded(volume_degraded,
                                    "Monitor volume updates are failing; audio may not be "
                                    "attenuated");
                }
                if (voice_active) {
                    applied_duck_percent = active_settings.duck_percent;
                    DuckingEvent event;
                    event.type = DuckingEventType::VoiceActive;
                    event.level = level;
                    event.duck_percent = active_settings.duck_percent;
                    on_event(event);
                } else {
                    applied_duck_percent.reset();
                    DuckingEvent event;
                    event.type = DuckingEventType::VoiceInactive;
                    event.level = level;
                    on_event(event);
                }
                ducked = voice_active;
            } else if (ducked && applied_duck_percent != active_settings.duck_percent) {
                if (!session->start_ramp(active_settings.duck_percent,
                                         active_settings.attack_fade_ms)) {
                    report_degraded(volume_degraded,
                                    "Monitor volume updates are failing; audio may not be "
                                    "attenuated");
                }
                applied_duck_percent = active_settings.duck_percent;
                DuckingEvent event;
                event.type = DuckingEventType::VoiceActive;
                event.level = level;
                event.duck_percent = active_settings.duck_percent;
                on_event(event);
            }

            // Drive the fade from the control tick instead of sleeping inside
            // it. This keeps VAD sampling alive during attack and release. The
            // tick never spawns a subprocess.
            if (!session->tick_ramp()) {
                report_degraded(volume_degraded,
                                "Monitor volume updates are failing; audio may not be attenuated");
            }

            std::this_thread::sleep_for(kTickInterval);
        }

        if (link_check.valid()) {
            // Never tear the session down while a link check may still use it.
            link_check.wait();
        }
        if (call_monitor != nullptr) {
            call_monitor->stop();
        }
        if (mic_monitor != nullptr) {
            mic_monitor->stop();
        }

        const DuckingSettings final_settings = settings.get();
        const int fade = std::min(std::max(final_settings.release_fade_ms, 0), 400);
        if (ducked || session->volume_percent() < 99.9) {
            session->ramp_to(100.0, fade, nullptr);
        }
        session->set_neutral();
        const RouteCleanupResult cleanup = session->stop();
        if (!cleanup.complete) {
            DuckingEvent event;
            event.type = DuckingEventType::RestoreFailed;
            event.message = describe_cleanup(cleanup);
            on_event(event);
            // Do not start another session while streams may still be attached
            // to the abandoned sink. The caller must surface this failure.
            return;
        }

        if (stop.load() || end == SessionEnd::StopRequested) {
            break;
        }

        if (end == SessionEnd::RoutingFailed || end == SessionEnd::SinkChanged) {
            DuckingEvent event;
            event.type = DuckingEventType::Recovering;
            event.message = end == SessionEnd::SinkChanged
                                ? "Default output changed; rebuilding the route"
                                : "Audio graph changed; rebuilding the route";
            on_event(event);
            interruptible_sleep(stop, std::chrono::milliseconds(100));
        }
    }
}

} // namespace pipeduck
