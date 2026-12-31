<?php

namespace Shop;

const LIMIT = 65;

function age(int $total, array $items, int $n = 3): ?int
{
    $each = array_map(function ($x) { return $x + 1; }, $items);
    $more = array_filter($items, fn ($x) => $x > 1);
    if (!$total || $total > LIMIT && $items) {
        return null;
    }
    if (!($total > 3) || !count($items)) return -$total;
    if ($total) { log($total, 'x'); } elseif ($n) { stop(); } else { go(); }
    for ($i = 0; $i < count($items); $i++) {
        if ($items[$i] === 3) continue;
        if ($items[$i] !== 4) break;
        $total += $items[$i];
    }
    foreach ($items as $key => $x) {
        foreach ($items as $y) {
            if ($x > 2) continue 2;
            break 2;
        }
    }
    while (true) {
        $total--;
        if ($total <= 1) break;
    }
    do { $total -= 1; } while ($total >= 5);
    return $items ? $total * 2 : 0;
}

final class Cart
{
    private int $size = 3;

    public function total($a, $b): string
    {
        $this->count += 1;
        try {
            $this->load();
        } catch (KeyError | ValueError $error) {
            throw new CartError('none');
        } finally {
            $this->close();
        }
        switch ($a) {
            case 1:
                return 'few';
            case 2:
                $b();
                break;
            default:
                return "x $b y";
        }
    }

    protected function rows($a, $b): array
    {
        $ok = [$a == $b, $a != $b, $a === $b, $a !== $b, $a <=> $b, $a instanceof Date, $a <> $b];
        $both = [$a && $b, $a || $b, $a ?? $b, !($a && $b), $a > 0 && !$b, $a and $b, $a xor $b, $a ?: $b, $a ? 1 : 2];
        $sums = [$a + $b, $a - $b, $a * $b, $a / $b, $a % $b, $a ** $b, $a & $b, $a | $b, $a ^ $b, $a << $b, $a >> $b, $a . $b, 'x' . $a . 'y'];
        $signs = [-$a, +$a, ~$a, -1, !$a, $a++, --$b];
        $chains = [$a?->b, $a?->b(), $a?->b->c(1)?->d];
        $casts = [(int) $a, (string) $a, (bool) $b, (array) $b, (float) $a];
        $some = [min($a, 1), max($b), array_any($a, $b), array_all($a, $b), trim($a), strtolower($a), array_values($a), array_merge($a, $b), in_array($a, $b, true), count($a), floor($a), round($a), ceil($a), abs($a), strlen($a), isset($a), empty($a)];
        $text = ['', "x", preg_match('/^a+[bc]?\d$/i', $a), ['a' => 1, 'b' => 2], [], [1, 2], [...$a, 1]];
        $last = $a;
        $last += $b; $last -= 1; $last *= 2; $last ??= 3; $last .= 'x';
        $this->push($this->size)->then(3);
        self::made($a);
        $m = match (true) {
            $a > 1 => 'one',
            $a, $b => 'two',
            default => 'none',
        };
        $n = match ($a) { 1, 2 => 'few', 3 => 'some', default => 'none' };
        return [$ok, $both, $sums, $signs, $some, $text, $chains, $last, true, false, $casts];
    }

    public function kind(int $x): bool { return $x > 1 && $this->veryLongNameOfAThing === $this->anotherLongName; }
    public function __construct(private int $a) { $this->b = $a > 1; }
    public static function made($a) { if ($a > 1) { log(0); }
        return $a > 2; }
    public function none(): void { return; }
    public function self(): static { yield 1; yield from $this->a; return $this; }
}
