#pragma once

#if defined(_WIN32)
#    ifndef NOMINMAX
#        define NOMINMAX
#    endif
#    include <windows.h>

#    if _WIN32_WINNT >= 0x0602 && defined(THREAD_POWER_THROTTLING_EXECUTION_SPEED) && defined(THREAD_POWER_THROTTLING_CURRENT_VERSION)
namespace transcribe::gigaam {

// A scheduling hint only. Leave unknown and already-high caller policies alone.
class CallerQos {
    THREAD_POWER_THROTTLING_STATE saved_{ THREAD_POWER_THROTTLING_CURRENT_VERSION, 0, 0 };
    bool restore_ = false;

  public:
    explicit CallerQos(bool enable) noexcept {
        if (!enable || !GetThreadInformation(GetCurrentThread(), ThreadPowerThrottling, &saved_, sizeof(saved_))) {
            return;
        }
        constexpr ULONG speed = THREAD_POWER_THROTTLING_EXECUTION_SPEED;
        if ((saved_.ControlMask & speed) && !(saved_.StateMask & speed)) {
            return;
        }

        auto high = saved_;
        high.ControlMask |= speed;
        high.StateMask &= ~speed;
        restore_ = SetThreadInformation(GetCurrentThread(), ThreadPowerThrottling, &high, sizeof(high)) != FALSE;
    }

    ~CallerQos() noexcept {
        if (restore_) {
            SetThreadInformation(GetCurrentThread(), ThreadPowerThrottling, &saved_, sizeof(saved_));
        }
    }

    CallerQos(const CallerQos &) = delete;
    CallerQos & operator=(const CallerQos &) = delete;
};

}  // namespace transcribe::gigaam
#    endif
#endif
