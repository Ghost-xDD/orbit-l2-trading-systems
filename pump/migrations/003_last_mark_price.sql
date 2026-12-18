ALTER TABLE positions ADD COLUMN last_mark_price REAL;

UPDATE positions SET last_mark_price = peak_price WHERE last_mark_price IS NULL;
