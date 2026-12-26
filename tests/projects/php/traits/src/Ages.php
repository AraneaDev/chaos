<?php

declare(strict_types=1);

namespace App;

trait Ages
{
    private int $age = 0;

    public function grow(int $years): static
    {
        $this->age += $years;

        return $this;
    }

    public function isOld(): bool
    {
        return $this->age > static::OLD;
    }
}
