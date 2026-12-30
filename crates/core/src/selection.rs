use std::collections::BTreeSet;

/// Seleccion de elementos por su indice. `order` es siempre la lista visible, en orden de pantalla.
#[derive(Clone, Debug, Default)]
pub struct Selection {
    items: BTreeSet<u32>,
    /// Extremo fijo de una seleccion con Mayus.
    anchor: Option<u32>,
    /// Elemento con el foco del teclado.
    cursor: Option<u32>,
}

impl Selection {
    pub fn contains(&self, index: u32) -> bool {
        self.items.contains(&index)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.items.iter().copied()
    }

    pub fn cursor(&self) -> Option<u32> {
        self.cursor
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn select_only(&mut self, index: u32) {
        self.items = BTreeSet::from([index]);
        self.anchor = Some(index);
        self.cursor = Some(index);
    }

    pub fn toggle(&mut self, index: u32) {
        if !self.items.remove(&index) {
            self.items.insert(index);
        }
        self.anchor = Some(index);
        self.cursor = Some(index);
    }

    /// Selecciona desde el ancla hasta `index`. Con `add`, conserva lo ya seleccionado.
    pub fn extend_to(&mut self, index: u32, add: bool, order: &[u32]) {
        let row = |wanted| order.iter().position(|&i| i == wanted);
        let anchor = self.anchor.filter(|&a| row(a).is_some()).unwrap_or(index);
        let (Some(a), Some(b)) = (row(anchor), row(index)) else {
            return;
        };
        if !add {
            self.items.clear();
        }
        self.items.extend(&order[a.min(b)..=a.max(b)]);
        self.anchor = Some(anchor);
        self.cursor = Some(index);
    }

    pub fn select_all(&mut self, order: &[u32]) {
        self.items = order.iter().copied().collect();
        self.cursor = self.cursor.or(order.first().copied());
        self.anchor = self.cursor;
    }

    pub fn select_many(&mut self, items: impl IntoIterator<Item = u32>) {
        self.items = items.into_iter().collect();
        self.anchor = self.items.first().copied();
        self.cursor = self.anchor;
    }

    /// Fila a la que lleva mover el cursor `delta` filas. Sin cursor, la primera o la ultima.
    pub fn step(&self, delta: isize, order: &[u32]) -> Option<usize> {
        let last = order.len().checked_sub(1)?;
        let current = self.cursor.and_then(|c| order.iter().position(|&i| i == c));
        Some(match current {
            Some(row) => row.saturating_add_signed(delta).min(last),
            None if delta < 0 => last,
            None => 0,
        })
    }

    /// Traduce los indices tras recargar la carpeta. Lo que ya no existe se descarta.
    pub fn remap(&mut self, new_index: impl Fn(u32) -> Option<u32>) {
        self.items = self.items.iter().filter_map(|&i| new_index(i)).collect();
        self.anchor = self.anchor.and_then(&new_index);
        self.cursor = self.cursor.and_then(&new_index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: [u32; 5] = [40, 10, 30, 0, 20];

    fn items(s: &Selection) -> Vec<u32> {
        s.iter().collect()
    }

    #[test]
    fn shift_follows_screen_order() {
        let mut s = Selection::default();
        s.select_only(10);
        s.extend_to(0, false, &ORDER);
        assert_eq!(items(&s), [0, 10, 30]);
        // El ancla no se mueve: ahora hacia el otro lado.
        s.extend_to(40, false, &ORDER);
        assert_eq!(items(&s), [10, 40]);
    }

    #[test]
    fn ctrl_toggles_and_ctrl_shift_adds() {
        let mut s = Selection::default();
        s.select_only(40);
        s.toggle(30);
        s.extend_to(20, true, &ORDER);
        assert_eq!(items(&s), [0, 20, 30, 40]);
        s.toggle(40);
        assert!(!s.contains(40));
    }

    #[test]
    fn keyboard_steps_clamp() {
        let mut s = Selection::default();
        assert_eq!(s.step(1, &ORDER), Some(0));
        assert_eq!(s.step(-1, &ORDER), Some(4));
        assert_eq!(s.step(1, &[]), None);
        s.select_only(30);
        assert_eq!(s.step(1, &ORDER), Some(3));
        assert_eq!(s.step(100, &ORDER), Some(4));
        assert_eq!(s.step(-100, &ORDER), Some(0));
    }

    #[test]
    fn remap_drops_missing() {
        let mut s = Selection::default();
        s.select_only(10);
        s.toggle(20);
        s.remap(|i| (i == 10).then_some(7));
        assert_eq!(items(&s), [7]);
        assert_eq!(s.cursor(), None);
    }

    #[test]
    fn extend_ignores_filtered_anchor() {
        let mut s = Selection::default();
        s.select_only(99);
        s.extend_to(30, false, &ORDER);
        assert_eq!(items(&s), [30]);
    }
}
