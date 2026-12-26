<?php

declare(strict_types=1);

namespace App;

final readonly class Point
{
    public function __construct(public int $x, public int $y = 0)
    {
        if ($x < 0) {
            throw new \RangeException('left of the map');
        }
    }

    public function right(int $steps): self
    {
        return new self($this->x + $steps, $this->y);
    }
}
