<?php

declare(strict_types=1);

namespace App;

class Siren
{
    public function sound(int $times): int
    {
        return $times * 2;
    }
}
