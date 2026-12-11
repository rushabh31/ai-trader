// EMA cross
// Buys when the fast average crosses above the slow one in an uptrend. The stop sits under the recent low.
let fast = param("fast", 9, 2, 50);
let slow = param("slow", 21, 5, 200);
let trend = param("trend", 100, 20, 400);

fn signal() {
    if in_position() {
        if ema(fast) < ema(slow) { return sell(0.6, "fast EMA fell below slow"); }
        // Follow the slow average up once the trade is working.
        return hold(#{ stop: ema(slow) - atr(14) });
    }
    if ema(fast) > ema(slow) && ema(fast, 1) <= ema(slow, 1) && close() > sma(trend) {
        return buy(0.7, "fast EMA crossed above slow, above the trend average",
                   #{ stop: lowest(10) - 0.2 * atr(14), target: close() + 3.0 * atr(14) });
    }
    hold()
}
