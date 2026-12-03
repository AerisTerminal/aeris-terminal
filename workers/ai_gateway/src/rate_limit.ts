export interface RateLimitResult {
  allowed: boolean;
  retryAfterSeconds: number;
  remainingMinute: number;
  remainingDay: number;
}

interface UserCounters {
  minuteWindow: number;
  minuteCount: number;
  dayWindow: number;
  dayCount: number;
}

const MAX_TRACKED_USERS = 2048;
const userBuckets = new Map<string, UserCounters>();

export function checkUserRateLimit(
  userSub: string,
  perMinuteLimit: number,
  perDayLimit: number,
  nowMs: number = Date.now(),
): RateLimitResult {
  const minuteWindow = Math.floor(nowMs / 60_000);
  const dayWindow = Math.floor(nowMs / 86_400_000);

  let entry = userBuckets.get(userSub);
  if (!entry) {
    if (userBuckets.size >= MAX_TRACKED_USERS) {
      const oldestKey = userBuckets.keys().next().value;
      if (oldestKey !== undefined) {
        userBuckets.delete(oldestKey);
      }
    }
    entry = {
      minuteWindow,
      minuteCount: 0,
      dayWindow,
      dayCount: 0,
    };
  } else {
    // Refresh insertion order for bounded LRU eviction.
    userBuckets.delete(userSub);
  }

  if (entry.minuteWindow !== minuteWindow) {
    entry.minuteWindow = minuteWindow;
    entry.minuteCount = 0;
  }
  if (entry.dayWindow !== dayWindow) {
    entry.dayWindow = dayWindow;
    entry.dayCount = 0;
  }

  if (entry.minuteCount >= perMinuteLimit) {
    userBuckets.set(userSub, entry);
    const nextMinuteMs = (minuteWindow + 1) * 60_000;
    return {
      allowed: false,
      retryAfterSeconds: Math.max(1, Math.ceil((nextMinuteMs - nowMs) / 1000)),
      remainingMinute: 0,
      remainingDay: Math.max(0, perDayLimit - entry.dayCount),
    };
  }

  if (entry.dayCount >= perDayLimit) {
    userBuckets.set(userSub, entry);
    const nextDayMs = (dayWindow + 1) * 86_400_000;
    return {
      allowed: false,
      retryAfterSeconds: Math.max(1, Math.ceil((nextDayMs - nowMs) / 1000)),
      remainingMinute: Math.max(0, perMinuteLimit - entry.minuteCount),
      remainingDay: 0,
    };
  }

  entry.minuteCount += 1;
  entry.dayCount += 1;
  userBuckets.set(userSub, entry);

  return {
    allowed: true,
    retryAfterSeconds: 0,
    remainingMinute: Math.max(0, perMinuteLimit - entry.minuteCount),
    remainingDay: Math.max(0, perDayLimit - entry.dayCount),
  };
}
