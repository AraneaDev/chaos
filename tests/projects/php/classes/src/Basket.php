<?php

declare(strict_types=1);

namespace App;

final class Basket
{
    /** @var array<string, int> */
    private array $pieces = [];

    public function add(string $fruit, int $pieces = 1): self
    {
        $this->pieces[$fruit] = ($this->pieces[$fruit] ?? 0) + $pieces;

        return $this;
    }

    public function count(): int
    {
        return array_sum($this->pieces);
    }

    public function isEmpty(): bool
    {
        return $this->pieces === [];
    }
}
