<?php

declare(strict_types=1);

namespace App;

interface HasSides
{
    public const int FEWEST = 3;

    public function sides(): int;
}

abstract class Shape implements HasSides
{
    abstract protected function side(): int;

    public function around(): int
    {
        return $this->sides() * $this->side();
    }

    public function isSimplest(): bool
    {
        return $this->sides() === self::FEWEST;
    }
}

final class Square extends Shape
{
    public function __construct(private int $side)
    {
    }

    public function sides(): int
    {
        return 4;
    }

    protected function side(): int
    {
        return $this->side;
    }
}
