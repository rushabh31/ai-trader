// MACD momentum
// Buys when the MACD line crosses above its signal line below zero, and sells the cross back down.
let fast = param("fast", 12, 2, 50);
let slow = param("slow", 26, 5, 200);
let smooth = param("signal", 9, 2, 50);

fn signal() {
    let now = macd(fast, slow, smooth);
    let before = macd(fast, slow, smooth, 1);
    if now.hist > 0.0 && before.hist <= 0.0 && now.line < 0.0 {
        return buy(0.65, "MACD crossed above its signal line from below zero",
                   #{ stop: close() - 2.0 * atr(14), target: close() + 3.5 * atr(14) });
    }
    if now.hist < 0.0 && before.hist >= 0.0 {
        return sell(0.6, "MACD crossed below its signal line");
    }
    hold()
}
