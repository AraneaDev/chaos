<?php

declare(strict_types=1);

namespace App;

final class Shelf
{
    /** @var array<string, int> */
    private array $stock = ['tea' => 1];

    /** @param list<int> $prices */
    public static function raise(array &$prices, int $by): void
    {
        foreach ($prices as &$price) {
            $price += $by;
        }
        unset($price);
        sort($prices);
    }

    public function &slot(string $name): int
    {
        $slot = &$this->stock[$name];

        return $slot;
    }

    public function stock(string $name): int
    {
        return $this->stock[$name];
    }
}
