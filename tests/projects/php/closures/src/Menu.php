<?php

declare(strict_types=1);

namespace App;

final class Menu
{
    /**
     * @param list<int> $prices
     * @return list<int>
     */
    public static function withTip(array $prices, int $tip): array
    {
        return array_map(fn (int $price): int => $price + $tip, $prices);
    }

    /**
     * @param list<int> $prices
     * @return list<int>
     */
    public static function cheap(array $prices): array
    {
        $isCheap = static function (int $price): bool {
            return $price < 10;
        };

        return array_values(array_filter($prices, $isCheap));
    }

    public static function first(?\ArrayObject $dishes): ?int
    {
        return $dishes?->count();
    }

    /** @return list<int> */
    public static function doubled(int ...$prices): array
    {
        return array_map(self::double(...), $prices);
    }

    private static function double(int $price): int
    {
        return 2 * $price;
    }
}
